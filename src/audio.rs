use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hound::{SampleFormat, WavSpec, WavWriter};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::SttProvider;
use crate::error::VoxError;

pub const SAMPLE_RATE_HZ: u32 = 16_000;
pub const CHANNELS: u16 = 1;
pub const RMS_WINDOW_SAMPLES: usize = 800; // 50 ms at 16 kHz -> 20 Hz updates
pub const MIN_UPLOAD_WAV_BYTES: u64 = 8_000;
pub const DEFAULT_COMPRESS_THRESHOLD_BYTES: u64 = 500_000;
/// Grace window on normal stop so in-flight Android Wi-Fi scrcpy + PipeWire audio
/// finishes arriving before closing the WAV (prevents clipping the final syllable).
pub const STOP_TAIL_DRAIN: Duration = Duration::from_millis(220);
/// Continuous rolling pre-roll buffer kept on the active virtual mic (`350 ms` = `11.2 KiB`)
/// so opening syllables spoken during the hold threshold are never lost.
pub const PRE_ROLL_SAMPLES: usize = (SAMPLE_RATE_HZ as usize * 350) / 1000;

/// Returns the WAV compression threshold for a given STT provider.
/// Local `whisper-server` and built-in offline `Parakeet` consume raw WAV directly without Opus transcoding.
pub fn upload_compress_threshold_for(provider: SttProvider) -> u64 {
    match provider {
        SttProvider::Local | SttProvider::Parakeet => u64::MAX,
        SttProvider::Groq | SttProvider::OpenAi => DEFAULT_COMPRESS_THRESHOLD_BYTES,
    }
}

const SILENCE_DBFS: f32 = -96.0;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(15);

static OGG_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq)]
pub struct RecordedClip {
    pub wav_path: PathBuf,
    pub duration_ms: u64,
    pub byte_len: u64,
    pub peak_db: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadAudio {
    pub path: PathBuf,
    pub mime: &'static str,
    pub cleanup_temp: bool,
}

impl Drop for UploadAudio {
    fn drop(&mut self) {
        if self.cleanup_temp {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub struct RecordingHandle {
    stop_token: CancellationToken,
    cancel_token: CancellationToken,
    join_handle: Option<JoinHandle<Result<RecordedClip, VoxError>>>,
    out_wav: PathBuf,
}

impl RecordingHandle {
    pub async fn stop(mut self) -> Result<RecordedClip, VoxError> {
        self.stop_token.cancel();
        match self.join_handle.take() {
            Some(handle) => handle
                .await
                .map_err(|err| VoxError::Audio(format!("recorder task join error: {err}")))?,
            None => Err(VoxError::Cancelled),
        }
    }

    pub async fn wait(mut self) -> Result<RecordedClip, VoxError> {
        match self.join_handle.take() {
            Some(handle) => handle
                .await
                .map_err(|err| VoxError::Audio(format!("recorder task join error: {err}")))?,
            None => Err(VoxError::Cancelled),
        }
    }

    pub async fn cancel(mut self) {
        self.cancel_token.cancel();
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.await;
        }
        let _ = fs::remove_file(&self.out_wav);
    }

    pub fn is_finished(&self) -> bool {
        self.join_handle
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
    }

    pub fn stop_token(&self) -> CancellationToken {
        self.stop_token.clone()
    }

    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel_token.clone()
    }
}

impl Drop for RecordingHandle {
    fn drop(&mut self) {
        if self.join_handle.is_some() {
            self.cancel_token.cancel();
        }
    }
}

pub fn compute_pcm16_rms(samples: &[i16]) -> (f32, f32) {
    if samples.is_empty() {
        return (0.0, SILENCE_DBFS);
    }

    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();

    if sum_sq <= 0.0 {
        return (0.0, SILENCE_DBFS);
    }

    let rms_norm = (sum_sq / samples.len() as f64).sqrt() / 32_768.0;
    let clamped = rms_norm.clamp(0.0, 1.0);
    let dbfs = (20.0 * rms_norm.log10()).clamp(f64::from(SILENCE_DBFS), 0.0);
    (clamped as f32, dbfs as f32)
}

pub fn decode_le_i16_stream(chunk: &[u8], carry: &mut Option<u8>, out: &mut Vec<i16>) {
    if chunk.is_empty() {
        return;
    }

    let mut slice = chunk;
    if let Some(lo) = carry.take() {
        out.push(i16::from_le_bytes([lo, slice[0]]));
        slice = &slice[1..];
    }

    let (pairs, remainder) = slice.as_chunks::<2>();
    for &pair in pairs {
        out.push(i16::from_le_bytes(pair));
    }

    if let Some(&rem) = remainder.first() {
        *carry = Some(rem);
    }
}

pub fn start_recording(
    source_name: &str,
    out_wav: PathBuf,
    max_duration_secs: u64,
    rms_tx: Option<watch::Sender<f32>>,
) -> Result<RecordingHandle, VoxError> {
    if let Some(parent) = out_wav.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let spec = WavSpec {
        channels: CHANNELS,
        sample_rate: SAMPLE_RATE_HZ,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let writer = WavWriter::create(&out_wav, spec)
        .map_err(|err| VoxError::Audio(format!("failed to create wav writer: {err}")))?;

    let target_arg = format!("--target={source_name}");
    let mut cmd = Command::new("pw-record");
    cmd.args([
        "--raw",
        "--latency=20ms",
        &target_arg,
        "--rate=16000",
        "--channels=1",
        "--format=s16",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);

    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            drop(writer);
            let _ = fs::remove_file(&out_wav);
            return Err(VoxError::Audio(format!("failed to spawn pw-record: {err}")));
        }
    };

    let Some(mut stdout) = child.stdout.take() else {
        drop(writer);
        let _ = fs::remove_file(&out_wav);
        return Err(VoxError::Audio(
            "pw-record stdout pipe was not available".to_string(),
        ));
    };

    let stop_token = CancellationToken::new();
    let cancel_token = CancellationToken::new();
    let max_samples = max_duration_secs
        .max(1)
        .saturating_mul(u64::from(SAMPLE_RATE_HZ));

    let task_stop = stop_token.clone();
    let task_cancel = cancel_token.clone();
    let task_out = out_wav.clone();

    let join_handle = tokio::spawn(async move {
        let mut writer = writer;
        let mut read_buf = [0u8; 4096];
        let mut carry: Option<u8> = None;
        let mut decoded: Vec<i16> = Vec::with_capacity(2048);
        let mut rms_window: Vec<i16> = Vec::with_capacity(RMS_WINDOW_SAMPLES);
        let mut samples_written: u64 = 0;
        let mut peak_db: f32 = SILENCE_DBFS;
        let mut cancelled = false;
        let mut read_err: Option<std::io::Error> = None;
        let mut stop_deadline: Option<tokio::time::Instant> = None;

        loop {
            let drain_sleep = async {
                match stop_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                biased;
                _ = task_cancel.cancelled() => {
                    cancelled = true;
                    break;
                }
                _ = task_stop.cancelled(), if stop_deadline.is_none() => {
                    stop_deadline = Some(tokio::time::Instant::now() + STOP_TAIL_DRAIN);
                }
                _ = drain_sleep, if stop_deadline.is_some() => {
                    break;
                }
                res = stdout.read(&mut read_buf) => {
                    match res {
                        Ok(0) => break,
                        Ok(n) => {
                            decoded.clear();
                            decode_le_i16_stream(&read_buf[..n], &mut carry, &mut decoded);

                            for &sample in &decoded {
                                if samples_written >= max_samples {
                                    break;
                                }
                                writer.write_sample(sample).map_err(|err| {
                                    VoxError::Audio(format!("wav write error: {err}"))
                                })?;
                                samples_written += 1;
                                rms_window.push(sample);

                                if rms_window.len() >= RMS_WINDOW_SAMPLES {
                                    let (norm, dbfs) = compute_pcm16_rms(&rms_window);
                                    if dbfs > peak_db {
                                        peak_db = dbfs;
                                    }
                                    if let Some(tx) = rms_tx.as_ref() {
                                        tx.send_replace(norm);
                                    }
                                    rms_window.clear();
                                }
                            }

                            if samples_written >= max_samples {
                                break;
                            }
                        }
                        Err(err) => {
                            read_err = Some(err);
                            break;
                        }
                    }
                }
            }
        }

        let _ = child.kill().await;
        let _ = child.wait().await;

        if cancelled {
            drop(writer);
            let _ = fs::remove_file(&task_out);
            return Err(VoxError::Cancelled);
        }

        if let Some(err) = read_err {
            drop(writer);
            let _ = fs::remove_file(&task_out);
            return Err(VoxError::Io(err));
        }

        if !rms_window.is_empty() {
            let (norm, dbfs) = compute_pcm16_rms(&rms_window);
            if dbfs > peak_db {
                peak_db = dbfs;
            }
            if let Some(tx) = rms_tx.as_ref() {
                tx.send_replace(norm);
            }
        }

        writer
            .finalize()
            .map_err(|err| VoxError::Audio(format!("wav finalize error: {err}")))?;

        let byte_len = fs::metadata(&task_out)?.len();
        let duration_ms = (samples_written * 1000) / u64::from(SAMPLE_RATE_HZ);

        Ok(RecordedClip {
            wav_path: task_out,
            duration_ms,
            byte_len,
            peak_db,
        })
    });

    Ok(RecordingHandle {
        stop_token,
        cancel_token,
        join_handle: Some(join_handle),
        out_wav,
    })
}

struct PreRollState {
    ring: VecDeque<i16>,
    active_tx: Option<mpsc::UnboundedSender<Vec<i16>>>,
}

impl PreRollState {
    fn new() -> Self {
        Self {
            ring: VecDeque::with_capacity(PRE_ROLL_SAMPLES),
            active_tx: None,
        }
    }

    fn push_samples(&mut self, samples: &[i16]) {
        if let Some(tx) = self.active_tx.as_ref() {
            if tx.send(samples.to_vec()).is_ok() {
                return;
            }
            self.active_tx = None;
        }
        for &s in samples {
            if self.ring.len() >= PRE_ROLL_SAMPLES {
                self.ring.pop_front();
            }
            self.ring.push_back(s);
        }
    }

    fn attach(&mut self) -> (Vec<i16>, mpsc::UnboundedReceiver<Vec<i16>>) {
        let preroll: Vec<i16> = self.ring.drain(..).collect();
        let (tx, rx) = mpsc::unbounded_channel();
        self.active_tx = Some(tx);
        (preroll, rx)
    }

    fn detach_and_clear(&mut self) {
        self.active_tx = None;
        self.ring.clear();
    }
}

/// Persistent low-overhead `pw-record` tap attached to `voxlink_mic` while `MicBridge`
/// is streaming. Eliminates per-dictation `pw-record` attach delay (~140 ms) and preserves
/// `350 ms` of pre-roll audio covering the hold-to-talk threshold.
pub struct PreRollTap {
    source_name: String,
    state: Arc<Mutex<PreRollState>>,
    alive: Arc<AtomicBool>,
    shutdown: CancellationToken,
    reader_task: Option<JoinHandle<()>>,
}

impl PreRollTap {
    pub fn start(source_name: &str) -> Result<Self, VoxError> {
        let target_arg = format!("--target={source_name}");
        let mut cmd = Command::new("pw-record");
        cmd.args([
            "--raw",
            "--latency=20ms",
            &target_arg,
            "--rate=16000",
            "--channels=1",
            "--format=s16",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }

        let mut child = cmd
            .spawn()
            .map_err(|err| VoxError::Audio(format!("failed to spawn preroll pw-record: {err}")))?;
        let Some(mut stdout) = child.stdout.take() else {
            return Err(VoxError::Audio(
                "preroll pw-record stdout pipe was not available".to_string(),
            ));
        };

        let state = Arc::new(Mutex::new(PreRollState::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let shutdown = CancellationToken::new();

        let task_state = Arc::clone(&state);
        let task_alive = Arc::clone(&alive);
        let task_shutdown = shutdown.clone();
        let task_source = source_name.to_string();

        let reader_task = tokio::spawn(async move {
            let mut read_buf = [0u8; 2048];
            let mut carry: Option<u8> = None;
            let mut decoded: Vec<i16> = Vec::with_capacity(1024);

            loop {
                tokio::select! {
                    biased;
                    _ = task_shutdown.cancelled() => break,
                    res = stdout.read(&mut read_buf) => {
                        match res {
                            Ok(0) => {
                                tracing::warn!("preroll pw-record reached EOF on '{task_source}'");
                                break;
                            }
                            Err(err) => {
                                tracing::warn!("preroll pw-record read error on '{task_source}': {err}");
                                break;
                            }
                            Ok(n) => {
                                decoded.clear();
                                decode_le_i16_stream(&read_buf[..n], &mut carry, &mut decoded);
                                if !decoded.is_empty() {
                                    let mut guard = task_state
                                        .lock()
                                        .expect("preroll state lock poisoned");
                                    guard.push_samples(&decoded);
                                }
                            }
                        }
                    }
                }
            }

            task_alive.store(false, Ordering::SeqCst);
            {
                let mut guard = task_state.lock().expect("preroll state lock poisoned");
                guard.detach_and_clear();
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        });

        Ok(Self {
            source_name: source_name.to_string(),
            state,
            alive,
            shutdown,
            reader_task: Some(reader_task),
        })
    }

    pub fn source_name(&self) -> &str {
        &self.source_name
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn start_recording(
        &self,
        out_wav: PathBuf,
        max_duration_secs: u64,
        rms_tx: Option<watch::Sender<f32>>,
    ) -> Result<RecordingHandle, VoxError> {
        if !self.is_alive() {
            return Err(VoxError::Audio("preroll tap is not alive".to_string()));
        }
        if let Some(parent) = out_wav.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }

        let spec = WavSpec {
            channels: CHANNELS,
            sample_rate: SAMPLE_RATE_HZ,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let writer = WavWriter::create(&out_wav, spec)
            .map_err(|err| VoxError::Audio(format!("failed to create wav writer: {err}")))?;

        let (preroll, mut chunk_rx) = {
            let mut guard = self.state.lock().expect("preroll state lock poisoned");
            guard.attach()
        };

        let stop_token = CancellationToken::new();
        let cancel_token = CancellationToken::new();
        let max_samples = max_duration_secs
            .max(1)
            .saturating_mul(u64::from(SAMPLE_RATE_HZ));

        let task_stop = stop_token.clone();
        let task_cancel = cancel_token.clone();
        let task_out = out_wav.clone();
        let task_state = Arc::clone(&self.state);

        let join_handle = tokio::spawn(async move {
            let mut writer = writer;
            let mut rms_window: Vec<i16> = Vec::with_capacity(RMS_WINDOW_SAMPLES);
            let mut samples_written: u64 = 0;
            let mut peak_db: f32 = SILENCE_DBFS;
            let mut cancelled = false;
            let mut stop_deadline: Option<tokio::time::Instant> = None;

            // Flush captured pre-roll audio immediately at 0 ms.
            for sample in preroll {
                if samples_written >= max_samples {
                    break;
                }
                writer
                    .write_sample(sample)
                    .map_err(|err| VoxError::Audio(format!("wav write error: {err}")))?;
                samples_written += 1;
                rms_window.push(sample);
                if rms_window.len() >= RMS_WINDOW_SAMPLES {
                    let (norm, dbfs) = compute_pcm16_rms(&rms_window);
                    if dbfs > peak_db {
                        peak_db = dbfs;
                    }
                    if let Some(tx) = rms_tx.as_ref() {
                        tx.send_replace(norm);
                    }
                    rms_window.clear();
                }
            }

            if samples_written < max_samples {
                loop {
                    let drain_sleep = async {
                        match stop_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending::<()>().await,
                        }
                    };

                    tokio::select! {
                        biased;
                        _ = task_cancel.cancelled() => {
                            cancelled = true;
                            break;
                        }
                        _ = task_stop.cancelled(), if stop_deadline.is_none() => {
                            stop_deadline = Some(tokio::time::Instant::now() + STOP_TAIL_DRAIN);
                        }
                        _ = drain_sleep, if stop_deadline.is_some() => {
                            break;
                        }
                        maybe_chunk = chunk_rx.recv() => {
                            let Some(chunk) = maybe_chunk else {
                                break;
                            };
                            for sample in chunk {
                                if samples_written >= max_samples {
                                    break;
                                }
                                writer
                                    .write_sample(sample)
                                    .map_err(|err| VoxError::Audio(format!("wav write error: {err}")))?;
                                samples_written += 1;
                                rms_window.push(sample);
                                if rms_window.len() >= RMS_WINDOW_SAMPLES {
                                    let (norm, dbfs) = compute_pcm16_rms(&rms_window);
                                    if dbfs > peak_db {
                                        peak_db = dbfs;
                                    }
                                    if let Some(tx) = rms_tx.as_ref() {
                                        tx.send_replace(norm);
                                    }
                                    rms_window.clear();
                                }
                            }
                            if samples_written >= max_samples {
                                break;
                            }
                        }
                    }
                }
            }

            // Clear pre-roll ring so audio from this session never leaks into the next dictation.
            {
                let mut guard = task_state.lock().expect("preroll state lock poisoned");
                guard.detach_and_clear();
            }

            if cancelled {
                drop(writer);
                let _ = fs::remove_file(&task_out);
                return Err(VoxError::Cancelled);
            }

            if !rms_window.is_empty() {
                let (norm, dbfs) = compute_pcm16_rms(&rms_window);
                if dbfs > peak_db {
                    peak_db = dbfs;
                }
                if let Some(tx) = rms_tx.as_ref() {
                    tx.send_replace(norm);
                }
            }

            writer
                .finalize()
                .map_err(|err| VoxError::Audio(format!("wav finalize error: {err}")))?;

            let byte_len = fs::metadata(&task_out)?.len();
            let duration_ms = (samples_written * 1000) / u64::from(SAMPLE_RATE_HZ);

            Ok(RecordedClip {
                wav_path: task_out,
                duration_ms,
                byte_len,
                peak_db,
            })
        });

        Ok(RecordingHandle {
            stop_token,
            cancel_token,
            join_handle: Some(join_handle),
            out_wav,
        })
    }
}

impl Drop for PreRollTap {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        self.shutdown.cancel();
        if let Ok(mut guard) = self.state.lock() {
            guard.detach_and_clear();
        }
        if let Some(handle) = self.reader_task.take() {
            handle.abort();
        }
    }
}

pub fn prepare_upload_audio(
    wav_path: &Path,
    compress_threshold_bytes: u64,
) -> Result<UploadAudio, VoxError> {
    prepare_upload_audio_with_ffmpeg(wav_path, compress_threshold_bytes, "ffmpeg")
}

pub fn prepare_upload_audio_with_ffmpeg(
    wav_path: &Path,
    compress_threshold_bytes: u64,
    ffmpeg_program: &str,
) -> Result<UploadAudio, VoxError> {
    let meta = fs::metadata(wav_path)?;
    let byte_len = meta.len();
    if byte_len < MIN_UPLOAD_WAV_BYTES {
        return Err(VoxError::RecordingTooShort);
    }

    if byte_len <= compress_threshold_bytes {
        return Ok(UploadAudio {
            path: wav_path.to_path_buf(),
            mime: "audio/wav",
            cleanup_temp: false,
        });
    }

    let parent = wav_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = wav_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    let seq = OGG_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ogg_path = parent.join(format!(".{stem}.{}.{seq}.ogg", std::process::id()));

    match run_ffmpeg_opus(ffmpeg_program, wav_path, &ogg_path, FFMPEG_TIMEOUT) {
        Ok(true) => Ok(UploadAudio {
            path: ogg_path,
            mime: "audio/ogg",
            cleanup_temp: true,
        }),
        _ => {
            let _ = fs::remove_file(&ogg_path);
            Ok(UploadAudio {
                path: wav_path.to_path_buf(),
                mime: "audio/wav",
                cleanup_temp: false,
            })
        }
    }
}

fn run_ffmpeg_opus(
    ffmpeg_program: &str,
    wav_path: &Path,
    ogg_path: &Path,
    timeout: Duration,
) -> Result<bool, VoxError> {
    let mut child = match StdCommand::new(ffmpeg_program)
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(wav_path)
        .args(["-c:a", "libopus", "-b:a", "32k", "-ar", "16000", "-ac", "1"])
        .arg(ogg_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return Ok(false),
    };

    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Ok(false);
            }
            let ok = fs::metadata(ogg_path).map(|m| m.len() > 0).unwrap_or(false);
            return Ok(ok);
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preroll_state_caps_ring_forwards_live_chunks_and_clears_on_detach() {
        let mut st = PreRollState::new();
        let big: Vec<i16> = (0..(PRE_ROLL_SAMPLES + 500) as i16).collect();
        st.push_samples(&big);

        let (preroll, mut rx) = st.attach();
        assert_eq!(preroll.len(), PRE_ROLL_SAMPLES);
        assert_eq!(preroll[0], 500);
        assert_eq!(
            preroll[PRE_ROLL_SAMPLES - 1],
            (PRE_ROLL_SAMPLES + 499) as i16
        );

        st.push_samples(&[42, -42]);
        assert_eq!(rx.try_recv().expect("live forwarded chunk"), vec![42, -42]);

        st.detach_and_clear();
        let (second_preroll, _rx2) = st.attach();
        assert!(
            second_preroll.is_empty(),
            "audio from previous session must not leak into next pre-roll"
        );
    }

    #[tokio::test]
    async fn dropping_preroll_state_unblocks_attached_receiver_immediately() {
        let state = Arc::new(Mutex::new(PreRollState::new()));
        let mut rx = {
            let mut guard = state.lock().expect("lock");
            guard.attach().1
        };
        // Simulate Drop for PreRollTap while recording task still holds Arc<Mutex<PreRollState>>.
        let held_by_recorder = Arc::clone(&state);
        {
            let mut guard = state.lock().expect("lock");
            guard.detach_and_clear();
        }
        let next = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("detach_and_clear must unblock recv immediately");
        assert!(next.is_none());
        drop(held_by_recorder);
    }
}
