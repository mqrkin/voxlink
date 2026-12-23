use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use voxlink::adb::{
    MdnsKind, TransportKind, build_qr_pairing_payload, parse_adb_devices, parse_mdns_services,
};
use voxlink::error::VoxError;
use voxlink::mic::{
    MicBridge, VirtualMicHandle, parse_pw_dump_scrcpy_node, parse_pw_link_attached,
};

static MIC_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_test_mic_name() -> String {
    let n = MIC_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("voxlink_test_{}_{n}", std::process::id())
}

#[test]
fn adb_devices_parser_prioritizes_usb_and_ignores_offline_unauthorized() {
    let raw = r#"
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
192.168.1.14:41235     device product:Pong model:A059 device:Pong transport_id:4
adb-deadbeef-123._adb-tls-connect._tcp device model:Pixel_9 transport_id:5
192.168.1.14:5555      offline transport_id:6
R5CX0123456            unauthorized usb:1-2 transport_id:7
00123456789ABCDEF      device usb:1-3 product:Pong model:A059 device:Pong transport_id:8
"#;

    let devs = parse_adb_devices(raw);
    assert_eq!(devs.len(), 3);

    // USB device must come first
    assert_eq!(devs[0].serial, "00123456789ABCDEF");
    assert_eq!(devs[0].transport, TransportKind::Usb);
    assert_eq!(devs[0].model.as_deref(), Some("A059"));

    // Wi-Fi devices follow in order
    assert_eq!(devs[1].serial, "192.168.1.14:41235");
    assert_eq!(devs[1].transport, TransportKind::Wifi);
    assert_eq!(devs[1].model.as_deref(), Some("A059"));

    assert_eq!(devs[2].serial, "adb-deadbeef-123._adb-tls-connect._tcp");
    assert_eq!(devs[2].transport, TransportKind::Wifi);
    assert_eq!(devs[2].model.as_deref(), Some("Pixel_9"));
}

#[test]
fn adb_mdns_parser_extracts_and_deduplicates_connect_and_pairing() {
    let raw = r#"
List of discovered mdns services
adb-001-a	_adb-tls-connect._tcp	192.168.1.14:41235
adb-001-b	_adb-tls-connect._tcp	192.168.1.14:41235
adb-002-a	_adb-tls-connect._tcp.	192.168.1.14:45001
studio-pair1	_adb-tls-pairing._tcp	192.168.1.14:36131
studio-pair2	_adb-tls-pairing._tcp	192.168.1.14:36131
other-svc	_http._tcp	192.168.1.14:8080
"#;

    let svcs = parse_mdns_services(raw);
    assert_eq!(svcs.len(), 3);
    assert_eq!(svcs[0].kind, MdnsKind::Connect);
    assert_eq!(svcs[0].endpoint, "192.168.1.14:41235");
    assert_eq!(svcs[1].kind, MdnsKind::Connect);
    assert_eq!(svcs[1].endpoint, "192.168.1.14:45001");
    assert_eq!(svcs[2].kind, MdnsKind::Pairing);
    assert_eq!(svcs[2].endpoint, "192.168.1.14:36131");
}

#[test]
fn qr_pairing_payload_formats_and_escapes_special_chars() {
    let simple = build_qr_pairing_payload("studio-voxlink", "123456");
    assert_eq!(simple, "WIFI:T:ADB;S:studio-voxlink;P:123456;;");

    let escaped = build_qr_pairing_payload("svc;a:b,c\\d", "p;w:1,2\\3");
    assert_eq!(escaped, r"WIFI:T:ADB;S:svc\;a\:b\,c\\d;P:p\;w\:1\,2\\3;;");
}

#[test]
fn pw_link_attached_matches_only_scrcpy_linked_to_target_virtual_mic() {
    let attached = r#"
scrcpy:output_FL
  |-> voxlink_mic:input_FL
scrcpy:output_FR
  |-> voxlink_mic:input_FR
voxlink_mic:input_FL
  |<- scrcpy:output_FL
"#;
    assert!(parse_pw_link_attached(attached, "voxlink_mic"));
    assert!(!parse_pw_link_attached(attached, "other_mic"));

    let unrelated = r#"
firefox:output_FL
  |-> voxlink_mic:input_FL
voxlink_mic:input_FL
  |<- firefox:output_FL
scrcpy:output_FL
  |-> alsa_output.pci:playback_FL
"#;
    assert!(!parse_pw_link_attached(unrelated, "voxlink_mic"));
    assert!(!parse_pw_link_attached("", "voxlink_mic"));
}

#[test]
fn pw_dump_parser_matches_exact_scrcpy_pid_and_rejects_other_pid_or_bad_json() {
    let dump = r#"[
      {
        "id": 10,
        "type": "PipeWire:Interface:Client",
        "info": { "props": { "application.process.id": 4242, "application.name": "scrcpy" } }
      },
      {
        "id": 11,
        "type": "PipeWire:Interface:Client",
        "info": { "props": { "application.process.id": 9999, "application.name": "scrcpy" } }
      },
      {
        "id": 20,
        "type": "PipeWire:Interface:Node",
        "info": { "props": { "node.name": "voxlink_mic", "media.class": "Audio/Source/Virtual" } }
      },
      {
        "id": 21,
        "type": "PipeWire:Interface:Node",
        "info": { "props": { "client.id": 10, "node.name": "scrcpy" } }
      },
      {
        "id": 22,
        "type": "PipeWire:Interface:Node",
        "info": { "props": { "client.id": 11, "node.name": "scrcpy" } }
      },
      {
        "id": 30,
        "type": "PipeWire:Interface:Port",
        "info": { "props": { "node.id": 20, "port.name": "input_FL", "port.direction": "in" } }
      },
      {
        "id": 31,
        "type": "PipeWire:Interface:Port",
        "info": { "props": { "node.id": 20, "port.name": "input_FR", "port.direction": "in" } }
      },
      {
        "id": 40,
        "type": "PipeWire:Interface:Link",
        "info": {
          "output-node-id": 21,
          "output-port-id": 35,
          "input-node-id": 20,
          "input-port-id": 30,
          "state": "active"
        }
      },
      {
        "id": 41,
        "type": "PipeWire:Interface:Link",
        "info": {
          "output-node-id": 21,
          "output-port-id": 36,
          "input-node-id": 20,
          "input-port-id": 31,
          "state": "active"
        }
      }
    ]"#;

    let found = parse_pw_dump_scrcpy_node(dump, 4242, "voxlink_mic")
        .expect("exact scrcpy PID linked to voxlink_mic must match");
    assert_eq!(found.client_id, 10);
    assert_eq!(found.node_id, 21);
    assert_eq!(found.linked_inputs.len(), 2);

    // Different video-only scrcpy PID must NOT match
    assert!(parse_pw_dump_scrcpy_node(dump, 9999, "voxlink_mic").is_none());
    // Wrong virtual mic name must NOT match
    assert!(parse_pw_dump_scrcpy_node(dump, 4242, "other_mic").is_none());
    // Malformed JSON must return None
    assert!(parse_pw_dump_scrcpy_node("{not valid json", 4242, "voxlink_mic").is_none());
}

#[tokio::test]
async fn live_pipewire_virtual_mic_lifecycle_creates_ports_and_unloads_cleanly() {
    let mic_name = unique_test_mic_name();

    {
        let _handle = VirtualMicHandle::ensure_virtual_mic(&mic_name, "VoxLink Test Mic")
            .await
            .expect("create PipeWire Audio/Source/Virtual");

        let sources = String::from_utf8_lossy(
            &Command::new("pactl")
                .args(["list", "short", "sources"])
                .output()
                .expect("pactl list short sources")
                .stdout,
        )
        .into_owned();
        assert!(
            sources
                .lines()
                .any(|line| line.split('\t').nth(1) == Some(mic_name.as_str())),
            "expected {mic_name} in pactl list short sources:\n{sources}"
        );

        let ports = String::from_utf8_lossy(
            &Command::new("pw-link")
                .arg("-io")
                .output()
                .expect("pw-link -io")
                .stdout,
        )
        .into_owned();
        assert!(
            ports
                .lines()
                .any(|l| l.trim() == format!("{mic_name}:input_FL")),
            "missing :input_FL in pw-link -io:\n{ports}"
        );
        assert!(
            ports
                .lines()
                .any(|l| l.trim() == format!("{mic_name}:capture_FL")),
            "missing :capture_FL in pw-link -io:\n{ports}"
        );
    }

    // After RAII Drop, source must be absent from PipeWire
    let sources_after = String::from_utf8_lossy(
        &Command::new("pactl")
            .args(["list", "short", "sources"])
            .output()
            .expect("pactl list short sources after drop")
            .stdout,
    )
    .into_owned();
    assert!(
        !sources_after
            .lines()
            .any(|line| line.split('\t').nth(1) == Some(mic_name.as_str())),
        "virtual mic {mic_name} leaked after Drop:\n{sources_after}"
    );
}

#[tokio::test]
async fn mic_bridge_start_fails_fast_on_unreachable_serial() {
    let mic_name = unique_test_mic_name();
    let started = Instant::now();
    let res = MicBridge::start(Some("127.0.0.1:1"), &mic_name).await;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(4),
        "unreachable serial took too long: {elapsed:?}"
    );
    match res {
        Err(VoxError::Adb(_)) => {}
        Err(other) => panic!("expected VoxError::Adb(_), got {other:?}"),
        Ok(_) => panic!("expected error for unreachable serial 127.0.0.1:1"),
    }
}

fn write_sine_wav(path: &std::path::Path, duration_secs: f32, freq_hz: f32) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).expect("create test wav");
    let total_samples = (duration_secs * 16_000.0) as usize;
    for i in 0..total_samples {
        let t = i as f32 / 16_000.0;
        let sample = ((2.0 * std::f32::consts::PI * freq_hz * t).sin() * 24_000.0) as i16;
        writer.write_sample(sample).expect("write sample");
    }
    writer.finalize().expect("finalize test wav");
}

#[test]
fn pcm16_rms_handles_silence_and_full_scale_sine() {
    let silence = vec![0i16; 800];
    let (norm_s, db_s) = voxlink::audio::compute_pcm16_rms(&silence);
    assert_eq!(norm_s, 0.0);
    assert!(db_s <= -90.0, "expected <= -90 dBFS on silence, got {db_s}");

    let sine: Vec<i16> = (0..1600)
        .map(|i| {
            let t = i as f32 / 16_000.0;
            ((2.0 * std::f32::consts::PI * 1000.0 * t).sin() * 32_767.0) as i16
        })
        .collect();
    let (norm_f, db_f) = voxlink::audio::compute_pcm16_rms(&sine);
    assert!(norm_f > 0.6, "expected normalized RMS > 0.6, got {norm_f}");
    assert!(
        db_f > -4.0,
        "expected dBFS > -4.0 on full-scale sine, got {db_f}"
    );
}

#[test]
fn le_i16_stream_decoder_preserves_alignment_across_odd_byte_chunks() {
    let expected = [0x1234i16, -0x2345i16, 0x007Fi16, -1i16, 32_000i16];
    let mut raw = Vec::new();
    for s in expected {
        raw.extend_from_slice(&s.to_le_bytes());
    }

    let mut carry = None;
    let mut decoded = Vec::new();
    // Feed intentionally misaligned odd-sized slices: 1, 3, 1, 2, 3 bytes
    for slice in [&raw[0..1], &raw[1..4], &raw[4..5], &raw[5..7], &raw[7..10]] {
        voxlink::audio::decode_le_i16_stream(slice, &mut carry, &mut decoded);
    }

    assert_eq!(carry, None);
    assert_eq!(decoded, expected);
}

struct TempAudioDir(std::path::PathBuf);

impl TempAudioDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "voxlink-audio-test-{}-{}",
            std::process::id(),
            MIC_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp audio dir");
        Self(dir)
    }
}

impl Drop for TempAudioDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn prepare_upload_audio_rejects_short_keeps_small_and_compresses_large_wav() {
    let base_guard = TempAudioDir::new();
    let base = &base_guard.0;

    // 1. Short clip (< 8000 bytes, ~0.1s) -> RecordingTooShort
    let short_wav = base.join("short.wav");
    write_sine_wav(&short_wav, 0.1, 440.0);
    let err = voxlink::audio::prepare_upload_audio(&short_wav, 500_000)
        .expect_err("short clip must be rejected");
    assert!(matches!(err, VoxError::RecordingTooShort));

    // 2. Normal 2s WAV (~64 KB) -> raw audio/wav, cleanup_temp = false
    let small_wav = base.join("small.wav");
    write_sine_wav(&small_wav, 2.0, 440.0);
    let small_upload =
        voxlink::audio::prepare_upload_audio(&small_wav, 500_000).expect("small wav upload");
    assert_eq!(small_upload.mime, "audio/wav");
    assert!(!small_upload.cleanup_temp);
    assert_eq!(small_upload.path, small_wav);

    // 3. Long 16s WAV (~512 KB) -> compressed audio/ogg, cleanup_temp = true, < 120 KB
    let large_wav = base.join("large.wav");
    write_sine_wav(&large_wav, 16.0, 440.0);
    assert!(std::fs::metadata(&large_wav).unwrap().len() > 500_000);

    let ogg_path;
    {
        let large_upload =
            voxlink::audio::prepare_upload_audio(&large_wav, 500_000).expect("large wav upload");
        assert_eq!(large_upload.mime, "audio/ogg");
        assert!(large_upload.cleanup_temp);
        let ogg_size = std::fs::metadata(&large_upload.path).unwrap().len();
        assert!(
            ogg_size > 0 && ogg_size < 120_000,
            "expected compressed Opus < 120 KB, got {ogg_size} bytes"
        );
        ogg_path = large_upload.path.clone();
    }
    assert!(
        !ogg_path.exists(),
        "temp compressed ogg must be cleaned up on Drop"
    );

    // 4. Local whisper-server provider bypasses Opus compression and keeps raw WAV even > 500 KB
    let local_threshold =
        voxlink::audio::upload_compress_threshold_for(voxlink::config::SttProvider::Local);
    assert_eq!(local_threshold, u64::MAX);
    let local_upload =
        voxlink::audio::prepare_upload_audio(&large_wav, local_threshold).expect("local wav");
    assert_eq!(local_upload.mime, "audio/wav");
    assert!(!local_upload.cleanup_temp);
    assert_eq!(local_upload.path, large_wav);

    // 5. Built-in offline Parakeet provider also bypasses Opus compression and keeps raw WAV
    let parakeet_threshold =
        voxlink::audio::upload_compress_threshold_for(voxlink::config::SttProvider::Parakeet);
    assert_eq!(parakeet_threshold, u64::MAX);
    let parakeet_upload =
        voxlink::audio::prepare_upload_audio(&large_wav, parakeet_threshold).expect("parakeet wav");
    assert_eq!(parakeet_upload.mime, "audio/wav");
    assert!(!parakeet_upload.cleanup_temp);
    assert_eq!(parakeet_upload.path, large_wav);
}

#[test]
fn prepare_upload_audio_handles_zero_byte_corrupt_large_and_missing_ffmpeg() {
    let base_guard = TempAudioDir::new();
    let base = &base_guard.0;

    let assert_no_ogg_files = |dir: &std::path::Path| {
        let ogg_files: Vec<_> = std::fs::read_dir(dir)
            .expect("read temp audio dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("ogg"))
            .collect();
        assert!(
            ogg_files.is_empty(),
            "expected zero leftover .ogg files, found {ogg_files:?}"
        );
    };

    // 1. 0-byte file -> RecordingTooShort
    let empty_wav = base.join("empty.wav");
    std::fs::write(&empty_wav, []).expect("create empty wav");
    let err = voxlink::audio::prepare_upload_audio(&empty_wav, 500_000)
        .expect_err("0-byte file must be rejected");
    assert!(matches!(err, VoxError::RecordingTooShort));

    // 2. Non-existent path -> VoxError::Io(_)
    let missing_wav = base.join("does-not-exist.wav");
    let err = voxlink::audio::prepare_upload_audio(&missing_wav, 500_000)
        .expect_err("missing path must return Io error");
    assert!(matches!(err, VoxError::Io(_)));

    // 3. Valid > 500 KB WAV with missing ffmpeg -> raw audio/wav fallback, zero .ogg
    let large_wav = base.join("large-missing-ffmpeg.wav");
    write_sine_wav(&large_wav, 16.0, 440.0);
    assert!(std::fs::metadata(&large_wav).unwrap().len() > 500_000);
    let fallback_missing = voxlink::audio::prepare_upload_audio_with_ffmpeg(
        &large_wav,
        500_000,
        "voxlink-nonexistent-ffmpeg-bin",
    )
    .expect("missing ffmpeg must fall back gracefully");
    assert_eq!(fallback_missing.mime, "audio/wav");
    assert!(!fallback_missing.cleanup_temp);
    assert_eq!(fallback_missing.path, large_wav);
    assert_no_ogg_files(base);

    // 4. Corrupt > 500 KB non-WAV bytes with real ffmpeg -> clean fallback, zero .ogg
    let corrupt_wav = base.join("corrupt-large.wav");
    let garbage: Vec<u8> = (0..520_000usize)
        .map(|i| ((i * 37 + 13) & 0xFF) as u8)
        .collect();
    std::fs::write(&corrupt_wav, garbage).expect("write corrupt large file");
    let fallback_corrupt = voxlink::audio::prepare_upload_audio(&corrupt_wav, 500_000)
        .expect("corrupt large wav must fall back gracefully");
    assert_eq!(fallback_corrupt.mime, "audio/wav");
    assert!(!fallback_corrupt.cleanup_temp);
    assert_eq!(fallback_corrupt.path, corrupt_wav);
    assert_no_ogg_files(base);
}

#[tokio::test]
async fn live_start_recording_auto_caps_at_1s_produces_valid_wav_and_emits_rms() {
    let mic_name = unique_test_mic_name();
    let _virtual_mic = VirtualMicHandle::ensure_virtual_mic(&mic_name, "VoxLink Rec Test")
        .await
        .expect("create test virtual mic");

    let out_wav = std::env::temp_dir().join(format!("{mic_name}.wav"));
    let _ = std::fs::remove_file(&out_wav);

    let (rms_tx, mut rms_rx) = tokio::sync::watch::channel(-1.0_f32);
    let rms_counter = tokio::spawn(async move {
        let mut updates = 0usize;
        while rms_rx.changed().await.is_ok() {
            let val = *rms_rx.borrow();
            assert!((0.0..=1.0).contains(&val), "RMS out of range: {val}");
            updates += 1;
        }
        updates
    });

    let started = Instant::now();
    let handle = voxlink::audio::start_recording(&mic_name, out_wav.clone(), 1, Some(rms_tx))
        .expect("start recording");

    let clip = tokio::time::timeout(Duration::from_secs(5), handle.wait())
        .await
        .expect("recording must auto-stop within 5s")
        .expect("recording clip");
    let elapsed = started.elapsed();

    let rms_updates = rms_counter.await.expect("rms counter join");
    assert!(
        rms_updates >= 5,
        "expected >= 5 RMS updates in 1s recording, got {rms_updates}"
    );
    assert!(
        elapsed >= Duration::from_millis(800) && elapsed <= Duration::from_secs(4),
        "expected ~1s auto-cap duration, got {elapsed:?}"
    );
    assert_eq!(clip.wav_path, out_wav);
    assert!(
        (900..=1100).contains(&clip.duration_ms),
        "expected ~1000ms clip duration, got {}ms",
        clip.duration_ms
    );

    // Verify valid 16 kHz mono 16-bit WAV header and sample count via hound
    let reader = hound::WavReader::open(&out_wav).expect("open recorded wav");
    let spec = reader.spec();
    assert_eq!(spec.channels, 1);
    assert_eq!(spec.sample_rate, 16_000);
    assert_eq!(spec.bits_per_sample, 16);
    assert_eq!(reader.len(), 16_000);

    let _ = std::fs::remove_file(&out_wav);
}

#[tokio::test]
async fn live_recording_stop_finalizes_and_cancel_deletes_temp_wav() {
    let mic_name = unique_test_mic_name();
    let _virtual_mic = VirtualMicHandle::ensure_virtual_mic(&mic_name, "VoxLink StopCancel Test")
        .await
        .expect("create test virtual mic");

    // 1. Explicit stop before max_duration_secs finalizes a valid WAV
    let stop_wav = std::env::temp_dir().join(format!("{mic_name}-stop.wav"));
    let _ = std::fs::remove_file(&stop_wav);
    let handle = voxlink::audio::start_recording(&mic_name, stop_wav.clone(), 30, None)
        .expect("start recording for stop");
    tokio::time::sleep(Duration::from_millis(350)).await;
    let clip = handle.stop().await.expect("stop recording");
    assert!(clip.duration_ms > 0);
    assert!(hound::WavReader::open(&stop_wav).is_ok());
    let _ = std::fs::remove_file(&stop_wav);

    // 2. Cancel removes the temporary WAV file cleanly
    let cancel_wav = std::env::temp_dir().join(format!("{mic_name}-cancel.wav"));
    let _ = std::fs::remove_file(&cancel_wav);
    let handle = voxlink::audio::start_recording(&mic_name, cancel_wav.clone(), 30, None)
        .expect("start recording for cancel");
    tokio::time::sleep(Duration::from_millis(150)).await;
    handle.cancel().await;
    assert!(!cancel_wav.exists(), "cancel must delete out_wav");
}

#[tokio::test]
async fn virtual_mic_teardown_and_recreate_preserves_ownership_across_reconnect() {
    let mic_name = unique_test_mic_name();

    // Create initial owned virtual mic
    let mut old_handle = VirtualMicHandle::ensure_virtual_mic(&mic_name, "VoxLink Handoff Test")
        .await
        .expect("create initial virtual mic");
    assert!(
        old_handle.is_owned(),
        "initial virtual mic handle must be owned"
    );
    assert!(old_handle.module_id().is_some(), "initial module_id");

    // Teardown old handle (async unload + drop) BEFORE recreating for reconnect
    old_handle.unload().await.expect("unload old virtual mic");
    assert!(old_handle.module_id().is_none());
    drop(old_handle);

    let sources_mid = String::from_utf8_lossy(
        &Command::new("pactl")
            .args(["list", "short", "sources"])
            .output()
            .expect("pactl list short sources after unload")
            .stdout,
    )
    .into_owned();
    assert!(
        !sources_mid
            .lines()
            .any(|line| line.split('\t').nth(1) == Some(mic_name.as_str())),
        "old virtual mic {mic_name} must be absent immediately after unload:\n{sources_mid}"
    );

    // Recreate virtual mic cleanly -> new handle must own the new module
    let new_handle = VirtualMicHandle::ensure_virtual_mic(&mic_name, "VoxLink Handoff Test")
        .await
        .expect("recreate virtual mic after teardown");
    assert!(
        new_handle.is_owned(),
        "recreated virtual mic handle must own its PipeWire module"
    );
    assert!(
        new_handle.module_id().is_some(),
        "recreated virtual mic must have an owned module_id"
    );

    // Live source and ports must be present while new_handle is alive
    let sources = String::from_utf8_lossy(
        &Command::new("pactl")
            .args(["list", "short", "sources"])
            .output()
            .expect("pactl list short sources")
            .stdout,
    )
    .into_owned();
    assert!(
        sources
            .lines()
            .any(|line| line.split('\t').nth(1) == Some(mic_name.as_str())),
        "recreated virtual mic {mic_name} missing from PipeWire:\n{sources}"
    );

    let ports = String::from_utf8_lossy(
        &Command::new("pw-link")
            .arg("-io")
            .output()
            .expect("pw-link -io")
            .stdout,
    )
    .into_owned();
    assert!(
        ports
            .lines()
            .any(|l| l.trim() == format!("{mic_name}:input_FL")),
        "recreated virtual mic missing :input_FL port"
    );

    // Dropping new_handle cleans up PipeWire completely
    drop(new_handle);
    let sources_after = String::from_utf8_lossy(
        &Command::new("pactl")
            .args(["list", "short", "sources"])
            .output()
            .expect("pactl list short sources after drop")
            .stdout,
    )
    .into_owned();
    assert!(
        !sources_after
            .lines()
            .any(|line| line.split('\t').nth(1) == Some(mic_name.as_str())),
        "recreated virtual mic {mic_name} leaked after Drop:\n{sources_after}"
    );
}
