use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use voxlink::config::{Config, SttProvider};

static SANDBOX_COUNTER: AtomicU64 = AtomicU64::new(0);

struct CleanRoomEnv {
    root: PathBuf,
    home: PathBuf,
    config_home: PathBuf,
    data_home: PathBuf,
    runtime_dir: PathBuf,
    socket_path: PathBuf,
}

impl CleanRoomEnv {
    fn new(tag: &str) -> Self {
        let id = SANDBOX_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("vx-e2e-{tag}-{}-{id}", std::process::id()));
        let home = root.join("home");
        let config_home = root.join("config");
        let data_home = root.join("data");
        let runtime_dir = root.join("run");

        fs::create_dir_all(&home).expect("create sandbox home");
        fs::create_dir_all(&config_home).expect("create sandbox config");
        fs::create_dir_all(&data_home).expect("create sandbox data");
        fs::create_dir_all(&runtime_dir).expect("create sandbox runtime");
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 sandbox runtime");

        let socket_path = runtime_dir.join("voxlink").join("daemon.sock");

        Self {
            root,
            home,
            config_home,
            data_home,
            runtime_dir,
            socket_path,
        }
    }

    fn config_path(&self) -> PathBuf {
        self.config_home.join("voxlink").join("config.toml")
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_voxlink"));
        cmd.env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_DATA_HOME", &self.data_home)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("VOXLINK_SOCKET", &self.socket_path)
            .env("VOXLINK_NO_NOTIFY", "1")
            .env("VOXLINK_NO_HOTKEY", "1")
            .env("WAYLAND_DISPLAY", "")
            .env("DISPLAY", "")
            .env_remove("GROQ_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("VOXLINK_API_KEY")
            .env_remove("NIRI_SOCKET")
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .env_remove("SWAYSOCK");
        cmd
    }
}

impl Drop for CleanRoomEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn spawn(mut cmd: Command) -> Self {
        let child = cmd.spawn().expect("spawn voxlink child process");
        Self { child: Some(child) }
    }

    fn id(&self) -> u32 {
        self.child.as_ref().expect("child already reaped").id()
    }

    fn wait_timeout(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            let child = self.child.as_mut()?;
            match child.try_wait().expect("try_wait child process") {
                Some(status) => {
                    self.child = None;
                    return Some(status);
                }
                None if Instant::now() >= deadline => return None,
                None => thread::sleep(Duration::from_millis(25)),
            }
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn write_sine_wav(path: &Path, duration_secs: usize) {
    let sample_rate = 16_000usize;
    let total_samples = sample_rate * duration_secs;
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sample_rate as u32,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).expect("create sine wav");
    for i in 0..total_samples {
        let phase = 2.0 * std::f32::consts::PI * 440.0 * (i as f32) / (sample_rate as f32);
        let sample = (phase.sin() * 8_000.0) as i16;
        writer.write_sample(sample).expect("write wav sample");
    }
    writer.finalize().expect("finalize sine wav");
}

async fn spawn_local_stt_mock(response_json: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local stt mock");
    let addr = listener.local_addr().expect("mock local addr");

    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };

        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            match stream.read(&mut tmp).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                }
            }
        };

        let header_text = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let mut headers = HashMap::new();
        for line in header_text.split("\r\n").skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }

        let mut body = buf[header_end..].to_vec();
        if let Some(cl) = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
        {
            while body.len() < cl {
                match stream.read(&mut tmp).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => body.extend_from_slice(&tmp[..n]),
                }
            }
        } else if headers
            .get("transfer-encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
        {
            while !body.windows(5).any(|w| w == b"0\r\n\r\n") {
                match stream.read(&mut tmp).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => body.extend_from_slice(&tmp[..n]),
                }
            }
        }

        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_json}",
            response_json.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
    });

    format!("http://{addr}/inference")
}

#[test]
fn fresh_user_cli_commands_succeed_without_preexisting_config() {
    let env = CleanRoomEnv::new("cli");

    let status = env
        .cmd()
        .arg("status")
        .output()
        .expect("run voxlink status");
    assert!(
        status.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(
        status_out.contains("Daemon: offline"),
        "stdout: {status_out}"
    );
    assert!(
        status_out.contains("Provider: groq"),
        "stdout: {status_out}"
    );
    assert!(
        status_out.contains("Virtual mic: voxlink_mic"),
        "stdout: {status_out}"
    );

    let qr = env
        .cmd()
        .args(["mic", "qr"])
        .output()
        .expect("run voxlink mic qr");
    assert!(
        qr.status.success(),
        "mic qr failed: {}",
        String::from_utf8_lossy(&qr.stderr)
    );
    let qr_out = String::from_utf8_lossy(&qr.stdout);
    assert!(
        qr_out.contains("WIFI:T:ADB;S:studio-voxlink-"),
        "stdout: {qr_out}"
    );

    let context = env
        .cmd()
        .arg("context")
        .current_dir(&env.home)
        .output()
        .expect("run voxlink context");
    assert!(
        context.status.success(),
        "context failed: {}",
        String::from_utf8_lossy(&context.stderr)
    );
    let context_out = String::from_utf8_lossy(&context.stdout);
    assert!(context_out.contains("Repo: none"), "stdout: {context_out}");

    let history = env
        .cmd()
        .args(["history", "list"])
        .output()
        .expect("run voxlink history list");
    assert!(
        history.status.success(),
        "history list failed: {}",
        String::from_utf8_lossy(&history.stderr)
    );
    let history_out = String::from_utf8_lossy(&history.stdout);
    assert!(
        history_out.contains("No dictation history entries."),
        "stdout: {history_out}"
    );

    // Negative path: toggle while daemon is offline must fail cleanly with actionable error.
    let toggle = env
        .cmd()
        .arg("toggle")
        .output()
        .expect("run voxlink toggle offline");
    assert!(
        !toggle.status.success(),
        "toggle unexpectedly succeeded while daemon offline"
    );
    let toggle_err = String::from_utf8_lossy(&toggle.stderr);
    assert!(toggle_err.contains("error:"), "stderr: {toggle_err}");
    assert!(
        toggle_err.contains("failed to connect to daemon socket"),
        "stderr: {toggle_err}"
    );
}

#[tokio::test]
async fn fresh_user_test_audio_cli_transcribes_against_local_mock_and_rejects_missing_key() {
    let env = CleanRoomEnv::new("audio");
    let wav_path = env.root.join("sample-2s.wav");
    write_sine_wav(&wav_path, 2);
    let wav_bytes = fs::metadata(&wav_path).expect("wav metadata").len();
    assert!(
        wav_bytes > 8_000,
        "expected >8000 byte WAV, got {wav_bytes}"
    );

    // Negative path: default Groq provider without any API key must fail cleanly.
    let mut neg_cmd = env.cmd();
    neg_cmd
        .args(["test-audio"])
        .arg(&wav_path)
        .current_dir(&env.home);
    let neg_out = tokio::process::Command::from(neg_cmd)
        .output()
        .await
        .expect("run voxlink test-audio without key");
    assert!(
        !neg_out.status.success(),
        "test-audio unexpectedly succeeded without API key"
    );
    let neg_err = String::from_utf8_lossy(&neg_out.stderr);
    assert!(neg_err.contains("API key is required"), "stderr: {neg_err}");

    // Positive path: local provider pointed at in-process mock HTTP server.
    let endpoint = spawn_local_stt_mock(r#"{"text": "clean room e2e ok"}"#.to_string()).await;
    let cfg = Config {
        provider: SttProvider::Local,
        endpoint_url: Some(endpoint),
        language: "en".to_string(),
        ..Config::default()
    };
    cfg.save(&env.config_path())
        .expect("save sandbox config.toml");

    let mut pos_cmd = env.cmd();
    pos_cmd
        .args(["test-audio"])
        .arg(&wav_path)
        .current_dir(&env.home);
    let pos_out = tokio::process::Command::from(pos_cmd)
        .output()
        .await
        .expect("run voxlink test-audio against mock");
    assert!(
        pos_out.status.success(),
        "test-audio failed: {}",
        String::from_utf8_lossy(&pos_out.stderr)
    );
    let pos_stdout = String::from_utf8_lossy(&pos_out.stdout);
    assert!(
        pos_stdout.contains("clean room e2e ok"),
        "stdout: {pos_stdout}"
    );
}

#[test]
fn fresh_user_daemon_lifecycle_ipc_roundtrip_and_clean_sigterm_shutdown() {
    let env = CleanRoomEnv::new("daemon");

    let mut daemon_cmd = env.cmd();
    daemon_cmd
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut daemon = ChildGuard::spawn(daemon_cmd);

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut last_stdout = String::new();
    let mut online = false;
    while Instant::now() < deadline {
        let out = env
            .cmd()
            .arg("status")
            .output()
            .expect("poll voxlink status");
        if out.status.success() {
            last_stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            if last_stdout.contains("Daemon: online") {
                online = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }

    assert!(
        online,
        "daemon failed to become online within 3s; last status: {last_stdout}"
    );
    assert!(last_stdout.contains("State: Idle"), "stdout: {last_stdout}");
    assert!(
        last_stdout.contains("Hotkey: hold · ` / ~ (disabled)"),
        "stdout: {last_stdout}"
    );

    let sock_mode = fs::metadata(&env.socket_path)
        .expect("stat daemon socket")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        sock_mode, 0o600,
        "daemon socket mode must be 0o600, got {sock_mode:#o}"
    );

    let pid = daemon.id() as libc::pid_t;
    let kill_rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    assert_eq!(kill_rc, 0, "failed to send SIGTERM to daemon pid {pid}");

    let exit_status = daemon
        .wait_timeout(Duration::from_secs(3))
        .expect("daemon did not exit within 3s after SIGTERM");
    assert!(
        exit_status.success(),
        "daemon exited with non-zero status after SIGTERM: {exit_status:?}"
    );
    assert!(
        !env.socket_path.exists(),
        "daemon failed to unlink socket {} on clean SIGTERM shutdown",
        env.socket_path.display()
    );
}

#[test]
fn fresh_user_model_status_delete_and_missing_parakeet_test_audio_fail_cleanly() {
    let env = CleanRoomEnv::new("parakeet");

    // Positive path: clean sandbox reports model metadata as not yet installed.
    let status = env
        .cmd()
        .args(["model", "status"])
        .output()
        .expect("run voxlink model status");
    assert!(
        status.status.success(),
        "model status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(
        status_out.contains("parakeet-tdt-0.6b-v3-int8"),
        "stdout: {status_out}"
    );
    assert!(status_out.contains("Installed: no"), "stdout: {status_out}");

    // Positive path: deleting from an empty/missing model dir is idempotent.
    let delete = env
        .cmd()
        .args(["model", "delete"])
        .output()
        .expect("run voxlink model delete");
    assert!(
        delete.status.success(),
        "model delete failed: {}",
        String::from_utf8_lossy(&delete.stderr)
    );

    // Negative path: test-audio with Parakeet selected and no model installed fails cleanly.
    let cfg = Config {
        provider: SttProvider::Parakeet,
        language: "en".to_string(),
        ..Config::default()
    };
    cfg.save(&env.config_path())
        .expect("save sandbox config.toml");

    let wav_path = env.root.join("parakeet-missing.wav");
    write_sine_wav(&wav_path, 2);

    let err_out = env
        .cmd()
        .args(["test-audio"])
        .arg(&wav_path)
        .current_dir(&env.home)
        .output()
        .expect("run voxlink test-audio with missing parakeet model");
    assert!(
        !err_out.status.success(),
        "test-audio unexpectedly succeeded without Parakeet model"
    );
    let stderr = String::from_utf8_lossy(&err_out.stderr);
    #[cfg(feature = "parakeet")]
    assert!(
        stderr.contains("voxlink model download"),
        "stderr: {stderr}"
    );
    #[cfg(not(feature = "parakeet"))]
    assert!(
        stderr.contains("built without the 'parakeet' feature"),
        "stderr: {stderr}"
    );
}
