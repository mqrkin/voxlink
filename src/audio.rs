use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hound::{SampleFormat, WavSpec, WavWriter};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::SttProvider;
use crate::error::VoxError;

pub const SAMPLE_RATE_HZ: u32 = 16_000;
pub const CHANNELS: u16 = 1;
pub const RMS_WINDOW_SAMPLES: usize = 800; // 50 ms at 16 kHz -> 20 Hz updates
pub const MIN_UPLOAD_WAV_BYTES: u64 = 8_000;
pub const DEFAULT_COMPRESS_THRESHOLD_BYTES: u64 = 500_000;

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

        loop {
            tokio::select! {
                biased;
                _ = task_cancel.cancelled() => {
                    cancelled = true;
                    break;
                }
                _ = task_stop.cancelled() => {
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
