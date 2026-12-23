use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use voxlink::audio::UploadAudio;
use voxlink::error::VoxError;
use voxlink::parakeet::{
    MAX_HOTWORDS, MODEL_FILES, ModelArtifact, ParakeetEngine, delete_model_dir,
    download_model_with_artifacts, extract_hotwords, inspect_model_dir_with,
};
use voxlink::stt::SttRequest;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempModelDir {
    path: PathBuf,
}

impl TempModelDir {
    fn new(prefix: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "voxlink-parakeet-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp model dir");
        Self { path }
    }
}

impl Drop for TempModelDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

#[derive(Clone)]
enum MockRoute {
    Ok {
        body: Vec<u8>,
        chunk_size: usize,
        chunk_delay: Duration,
    },
    Error {
        status: &'static str,
        body: Vec<u8>,
    },
}

struct MockServerHandle {
    base_url: String,
    request_count: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockServerHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn spawn_mock_file_server(routes: HashMap<String, MockRoute>) -> MockServerHandle {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock http listener");
    let addr = listener.local_addr().expect("local addr");
    let routes = Arc::new(routes);
    let request_count = Arc::new(AtomicUsize::new(0));
    let count_clone = Arc::clone(&request_count);

    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let routes = Arc::clone(&routes);
            let count = Arc::clone(&count_clone);
            tokio::spawn(async move {
                let mut req_buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut req_buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                count.fetch_add(1, Ordering::SeqCst);

                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let path = req_str
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");

                let route = routes.get(path).cloned().unwrap_or(MockRoute::Error {
                    status: "404 Not Found",
                    body: b"not found".to_vec(),
                });

                match route {
                    MockRoute::Ok {
                        body,
                        chunk_size,
                        chunk_delay,
                    } => {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        if stream.write_all(header.as_bytes()).await.is_err() {
                            return;
                        }
                        let step = chunk_size.max(1);
                        for chunk in body.chunks(step) {
                            if !chunk_delay.is_zero() {
                                tokio::time::sleep(chunk_delay).await;
                            }
                            if stream.write_all(chunk).await.is_err() {
                                return;
                            }
                            let _ = stream.flush().await;
                        }
                    }
                    MockRoute::Error { status, body } => {
                        let header = format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes()).await;
                        let _ = stream.write_all(&body).await;
                    }
                }
            });
        }
    });

    MockServerHandle {
        base_url: format!("http://{addr}"),
        request_count,
        task,
    }
}

#[tokio::test]
async fn download_model_streams_verifies_sha256_reports_progress_and_skips_valid_on_resume() {
    let dir = TempModelDir::new("stream-resume");
    let target_dir = dir.path.join("model");

    let payload1 = vec![0xABu8; 320 * 1024];
    let payload2 = vec![0xCDu8; 40 * 1024];
    let payload3 = b"hello\nworld\nparakeet\n".to_vec();

    let artifacts = [
        ModelArtifact {
            filename: "encoder.onnx",
            expected_bytes: payload1.len() as u64,
            sha256: leak_str(sha256_hex(&payload1)),
        },
        ModelArtifact {
            filename: "decoder.onnx",
            expected_bytes: payload2.len() as u64,
            sha256: leak_str(sha256_hex(&payload2)),
        },
        ModelArtifact {
            filename: "vocab.txt",
            expected_bytes: payload3.len() as u64,
            sha256: leak_str(sha256_hex(&payload3)),
        },
    ];
    let total_bytes: u64 = artifacts.iter().map(|a| a.expected_bytes).sum();

    let routes = HashMap::from([
        (
            "/encoder.onnx".to_string(),
            MockRoute::Ok {
                body: payload1.clone(),
                chunk_size: 32 * 1024,
                chunk_delay: Duration::ZERO,
            },
        ),
        (
            "/decoder.onnx".to_string(),
            MockRoute::Ok {
                body: payload2.clone(),
                chunk_size: 16 * 1024,
                chunk_delay: Duration::ZERO,
            },
        ),
        (
            "/vocab.txt".to_string(),
            MockRoute::Ok {
                body: payload3.clone(),
                chunk_size: 1024,
                chunk_delay: Duration::ZERO,
            },
        ),
    ]);
    let server = spawn_mock_file_server(routes).await;

    let progress = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
    let prog_cb = Arc::clone(&progress);
    let status = download_model_with_artifacts(
        &server.base_url,
        &target_dir,
        &artifacts,
        CancellationToken::new(),
        move |dl, tot| {
            prog_cb.lock().unwrap().push((dl, tot));
        },
    )
    .await
    .expect("download 3 artifacts");

    assert!(status.installed);
    assert_eq!(status.bytes_on_disk, total_bytes);
    assert_eq!(status.total_bytes, total_bytes);
    assert_eq!(server.request_count.load(Ordering::SeqCst), 3);

    let events = progress.lock().unwrap().clone();
    assert!(!events.is_empty(), "must report progress callbacks");
    assert_eq!(events.last().copied(), Some((total_bytes, total_bytes)));
    for win in events.windows(2) {
        assert!(
            win[0].0 <= win[1].0,
            "progress bytes must be monotonically non-decreasing: {events:?}"
        );
        assert_eq!(win[0].1, total_bytes);
        assert_eq!(win[1].1, total_bytes);
    }

    let inspected = inspect_model_dir_with(&target_dir, &artifacts);
    assert!(inspected.installed);
    assert_eq!(inspected.bytes_on_disk, total_bytes);

    // Zero .part leftovers
    let part_files: Vec<_> = fs::read_dir(&target_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".part"))
        .collect();
    assert!(
        part_files.is_empty(),
        "leftover .part files: {part_files:?}"
    );

    // Resume on already-valid files: 0 redundant HTTP requests
    server.request_count.store(0, Ordering::SeqCst);
    let resumed = download_model_with_artifacts(
        &server.base_url,
        &target_dir,
        &artifacts,
        CancellationToken::new(),
        |_, _| {},
    )
    .await
    .expect("resume valid artifacts");
    assert!(resumed.installed);
    assert_eq!(
        server.request_count.load(Ordering::SeqCst),
        0,
        "already-valid files must not trigger redundant HTTP requests"
    );

    // Corrupt existing same-size file -> must detect bad SHA-256 and re-download only that file
    let mut corrupted = payload2.clone();
    corrupted[0] ^= 0xFF;
    fs::write(target_dir.join("decoder.onnx"), &corrupted).unwrap();
    let repaired = download_model_with_artifacts(
        &server.base_url,
        &target_dir,
        &artifacts,
        CancellationToken::new(),
        |_, _| {},
    )
    .await
    .expect("re-download corrupted same-size artifact");
    assert!(repaired.installed);
    assert_eq!(
        server.request_count.load(Ordering::SeqCst),
        1,
        "corrupted same-size file must be re-downloaded"
    );
    assert_eq!(fs::read(target_dir.join("decoder.onnx")).unwrap(), payload2);
}

#[tokio::test]
async fn download_model_rejects_sha256_mismatch_and_http_500_without_leaving_corrupt_files() {
    let dir = TempModelDir::new("bad-sha-500");
    let target_dir = dir.path.join("sha-mismatch");

    let payload1 = b"good-encoder-bytes".to_vec();
    let expected2 = b"expected-decoder-bytes".to_vec();
    let tampered2 = b"tampered-decoder-bytes".to_vec();
    assert_eq!(expected2.len(), tampered2.len());

    let artifacts = [
        ModelArtifact {
            filename: "encoder.onnx",
            expected_bytes: payload1.len() as u64,
            sha256: leak_str(sha256_hex(&payload1)),
        },
        ModelArtifact {
            filename: "decoder.onnx",
            expected_bytes: expected2.len() as u64,
            sha256: leak_str(sha256_hex(&expected2)),
        },
    ];

    let sha_server = spawn_mock_file_server(HashMap::from([
        (
            "/encoder.onnx".to_string(),
            MockRoute::Ok {
                body: payload1.clone(),
                chunk_size: 4096,
                chunk_delay: Duration::ZERO,
            },
        ),
        (
            "/decoder.onnx".to_string(),
            MockRoute::Ok {
                body: tampered2,
                chunk_size: 4096,
                chunk_delay: Duration::ZERO,
            },
        ),
    ]))
    .await;

    let err = download_model_with_artifacts(
        &sha_server.base_url,
        &target_dir,
        &artifacts,
        CancellationToken::new(),
        |_, _| {},
    )
    .await
    .expect_err("SHA-256 mismatch must error");
    assert!(
        matches!(err, VoxError::Config(_) | VoxError::SttHttp { .. }),
        "unexpected error variant: {err:?}"
    );
    assert!(!target_dir.join("decoder.onnx").exists());
    assert!(!target_dir.join(".decoder.onnx.part").exists());
    assert!(!inspect_model_dir_with(&target_dir, &artifacts).installed);

    // Repeat with HTTP 500
    let http500_dir = dir.path.join("http-500");
    let err_server = spawn_mock_file_server(HashMap::from([
        (
            "/encoder.onnx".to_string(),
            MockRoute::Error {
                status: "500 Internal Server Error",
                body: b"upstream unavailable".to_vec(),
            },
        ),
        (
            "/decoder.onnx".to_string(),
            MockRoute::Ok {
                body: expected2,
                chunk_size: 4096,
                chunk_delay: Duration::ZERO,
            },
        ),
    ]))
    .await;

    let err = download_model_with_artifacts(
        &err_server.base_url,
        &http500_dir,
        &artifacts,
        CancellationToken::new(),
        |_, _| {},
    )
    .await
    .expect_err("HTTP 500 must error");
    assert!(
        matches!(err, VoxError::SttHttp { status: 500, .. }),
        "expected SttHttp 500, got: {err:?}"
    );
    assert!(!http500_dir.join("encoder.onnx").exists());
    assert!(!http500_dir.join(".encoder.onnx.part").exists());
    assert!(!inspect_model_dir_with(&http500_dir, &artifacts).installed);
}

#[tokio::test]
async fn download_model_cancellation_aborts_promptly_and_cleans_part_file() {
    let dir = TempModelDir::new("cancel");
    let target_dir = dir.path.join("model");

    let payload = vec![0x55u8; 64 * 1024];
    let artifacts = [ModelArtifact {
        filename: "slow-encoder.onnx",
        expected_bytes: payload.len() as u64,
        sha256: leak_str(sha256_hex(&payload)),
    }];

    // Streams 1 KB every 50 ms (~3.2 seconds total)
    let server = spawn_mock_file_server(HashMap::from([(
        "/slow-encoder.onnx".to_string(),
        MockRoute::Ok {
            body: payload,
            chunk_size: 1024,
            chunk_delay: Duration::from_millis(50),
        },
    )]))
    .await;

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        cancel_trigger.cancel();
    });

    let started = Instant::now();
    let err =
        download_model_with_artifacts(&server.base_url, &target_dir, &artifacts, cancel, |_, _| {})
            .await
            .expect_err("cancelled download must fail");
    let elapsed = started.elapsed();

    assert!(
        matches!(err, VoxError::Cancelled),
        "expected VoxError::Cancelled, got: {err:?}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "cancellation took too long: {elapsed:?}"
    );
    assert!(!target_dir.join("slow-encoder.onnx").exists());
    assert!(!target_dir.join(".slow-encoder.onnx.part").exists());
}

#[test]
fn delete_model_dir_removes_only_model_files_and_preserves_unrelated_user_files() {
    let dir = TempModelDir::new("delete-safe");
    let target_dir = dir.path.join("custom-dir");
    fs::create_dir_all(&target_dir).unwrap();

    for artifact in MODEL_FILES {
        fs::write(target_dir.join(artifact.filename), b"dummy-model-bytes").unwrap();
    }
    fs::write(
        target_dir.join(".encoder-model.int8.onnx.part"),
        b"partial-bytes",
    )
    .unwrap();
    let unrelated = target_dir.join("notes.txt");
    fs::write(&unrelated, b"keep my personal notes").unwrap();

    let freed = delete_model_dir(&target_dir).expect("delete model files");
    assert!(freed > 0, "expected freed bytes > 0");

    for artifact in MODEL_FILES {
        assert!(!target_dir.join(artifact.filename).exists());
    }
    assert!(!target_dir.join(".encoder-model.int8.onnx.part").exists());
    assert!(unrelated.exists(), "unrelated user file must be preserved");
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep my personal notes");
}

#[test]
fn extract_hotwords_prioritizes_glossary_deduplicates_and_respects_budget() {
    let glossary = vec![
        "PipeWire".to_string(),
        "Cargo.toml".to_string(),
        "pipewire".to_string(),
    ];
    let prompt = "Repository: voxlink, branch: main, Changed files: src/parakeet.rs, CancellationToken, Terms: PipeWire, to, a, ok, Wayland";

    let terms = extract_hotwords(prompt, &glossary, 5);
    assert_eq!(terms.len(), 5, "must respect max_terms budget: {terms:?}");
    assert_eq!(terms[0], "PipeWire");
    assert_eq!(terms[1], "Cargo.toml");

    let all = extract_hotwords(prompt, &glossary, MAX_HOTWORDS);
    assert!(all.iter().any(|t| t == "CancellationToken"));
    assert!(all.iter().any(|t| t == "voxlink"));
    assert!(all.iter().any(|t| t == "Wayland"));
    assert!(
        !all.iter().any(|t| t.eq_ignore_ascii_case("repository")
            || t.eq_ignore_ascii_case("branch")
            || t.eq_ignore_ascii_case("changed")
            || t.eq_ignore_ascii_case("files")
            || t.eq_ignore_ascii_case("terms")),
        "boilerplate labels must be stripped: {all:?}"
    );
    assert!(
        !all.iter().any(|t| t == "to" || t == "a" || t == "ok"),
        "< 3 char noise must be filtered: {all:?}"
    );
    assert_eq!(
        all.iter()
            .filter(|t| t.eq_ignore_ascii_case("pipewire"))
            .count(),
        1,
        "hotwords must be deduplicated case-insensitively: {all:?}"
    );
}

#[test]
fn parakeet_engine_errors_cleanly_when_model_missing_or_feature_disabled() {
    let dir = TempModelDir::new("missing-model");
    let wav_path = dir.path.join("dummy.wav");
    fs::write(&wav_path, b"RIFF0000WAVE").unwrap();

    let engine = ParakeetEngine::default();
    assert!(!engine.is_loaded());

    let err = engine
        .transcribe(
            &dir.path,
            SttRequest {
                audio: UploadAudio {
                    path: wav_path,
                    mime: "audio/wav",
                    cleanup_temp: false,
                },
                prompt: String::new(),
                language: "en".to_string(),
            },
            &[],
            CancellationToken::new(),
        )
        .expect_err("missing model or disabled feature must error");

    assert!(!engine.is_loaded());
    match err {
        VoxError::Config(msg) => {
            #[cfg(feature = "parakeet")]
            assert!(
                msg.contains("voxlink model download"),
                "expected download guidance, got: {msg}"
            );
            #[cfg(not(feature = "parakeet"))]
            assert!(
                msg.contains("built without the 'parakeet' feature"),
                "expected feature-disabled guidance, got: {msg}"
            );
        }
        other => panic!("expected VoxError::Config, got: {other:?}"),
    }
}
