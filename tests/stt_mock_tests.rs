use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use voxlink::audio::UploadAudio;
use voxlink::config::{Config, SttProvider};
use voxlink::error::VoxError;
use voxlink::stt::{
    SegmentProb, SttClient, SttRequest, filter_transcript, filter_transcript_for_language,
    format_whisper_prompt, response_format_for_model,
};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempAudioFile {
    path: PathBuf,
}

impl TempAudioFile {
    fn new_wav(prefix: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "voxlink-stt-{prefix}-{}-{id}.wav",
            std::process::id()
        ));
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).expect("create test wav");
        for _ in 0..8_000 {
            writer.write_sample(1200i16).expect("write sample");
        }
        writer.finalize().expect("finalize test wav");
        Self { path }
    }

    fn upload(&self) -> UploadAudio {
        UploadAudio {
            path: self.path.clone(),
            mime: "audio/wav",
            cleanup_temp: false,
        }
    }
}

impl Drop for TempAudioFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct CapturedRequest {
    request_line: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn spawn_mock_http_server(
    status_line: &'static str,
    content_type: &'static str,
    response_body: String,
    delay: Duration,
) -> (String, oneshot::Receiver<CapturedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock http listener");
    let addr = listener.local_addr().expect("mock local addr");
    let (tx, rx) = oneshot::channel();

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
        let mut lines = header_text.split("\r\n");
        let request_line = lines.next().unwrap_or_default().to_string();
        let mut headers = HashMap::new();
        for line in lines {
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
            // Drain chunked body until terminating 0\r\n\r\n
            while !body.windows(5).any(|w| w == b"0\r\n\r\n") {
                match stream.read(&mut tmp).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => body.extend_from_slice(&tmp[..n]),
                }
            }
        }

        let _ = tx.send(CapturedRequest {
            request_line,
            headers,
            body,
        });

        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }

        let resp = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
            response_body.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
    });

    (format!("http://{addr}"), rx)
}

#[tokio::test]
async fn groq_provider_posts_multipart_with_bearer_and_parses_verbose_json() {
    let body = r#"{
        "text": "  поправь   git_context \n и pipewire  ",
        "segments": [{"no_speech_prob": 0.12}]
    }"#
    .to_string();
    let (base_url, cap_rx) =
        spawn_mock_http_server("200 OK", "application/json", body, Duration::ZERO).await;

    let cfg = Config {
        provider: SttProvider::Groq,
        api_key: "test-secret-123".to_string(),
        endpoint_url: Some(format!("{base_url}/openai/v1/audio/transcriptions")),
        model: "whisper-large-v3-turbo".to_string(),
        language: "ru".to_string(),
        ..Config::default()
    };

    let client = SttClient::new_with_env(&cfg, |_| None).expect("build groq client");
    let wav = TempAudioFile::new_wav("groq");
    let res = client
        .transcribe(
            SttRequest {
                audio: wav.upload(),
                prompt: "voxlink, PipeWire".to_string(),
                language: "ru".to_string(),
            },
            CancellationToken::new(),
        )
        .await
        .expect("transcribe groq");

    assert_eq!(res.text, "поправь git_context и pipewire");
    assert!(!res.dropped_as_silence);
    assert_eq!(res.provider_label, "groq");

    let captured = cap_rx.await.expect("captured request");
    assert!(
        captured
            .request_line
            .starts_with("POST /openai/v1/audio/transcriptions")
    );
    assert_eq!(
        captured.headers.get("authorization").map(String::as_str),
        Some("Bearer test-secret-123")
    );
    let body_str = String::from_utf8_lossy(&captured.body);
    assert!(body_str.contains("name=\"model\"") && body_str.contains("whisper-large-v3-turbo"));
    assert!(body_str.contains("name=\"language\"") && body_str.contains("ru"));
    assert!(
        body_str.contains("name=\"prompt\"")
            && body_str.contains(
                "Обычная русская речь. Термины: voxlink, PipeWire. Продолжаем по-русски."
            ),
        "expected Cyrillic-anchored prompt on wire for ru, got: {body_str}"
    );
    assert!(body_str.contains("name=\"response_format\"") && body_str.contains("verbose_json"));
    assert!(body_str.contains("name=\"file\""));
}

#[tokio::test]
async fn local_provider_posts_without_api_key_and_parses_text_json() {
    let (base_url, cap_rx) = spawn_mock_http_server(
        "200 OK",
        "application/json",
        r#"{"text": "  локальный whisper работает  "}"#.to_string(),
        Duration::ZERO,
    )
    .await;

    let cfg = Config {
        provider: SttProvider::Local,
        api_key: String::new(),
        endpoint_url: Some(format!("{base_url}/inference")),
        model: "whisper-1".to_string(),
        language: "ru".to_string(),
        ..Config::default()
    };

    let client = SttClient::new_with_env(&cfg, |_| None).expect("build local client");
    let wav = TempAudioFile::new_wav("local");
    let res = client
        .transcribe(
            SttRequest {
                audio: wav.upload(),
                prompt: "voxlink".to_string(),
                language: "ru".to_string(),
            },
            CancellationToken::new(),
        )
        .await
        .expect("transcribe local");

    assert_eq!(res.text, "локальный whisper работает");
    assert!(!res.dropped_as_silence);
    assert_eq!(res.provider_label, "local");

    let captured = cap_rx.await.expect("captured local request");
    assert!(captured.request_line.starts_with("POST /inference"));
    assert!(
        !captured.headers.contains_key("authorization"),
        "local provider without key must not send Authorization header"
    );
}

#[tokio::test]
async fn http_401_and_500_return_stt_http_and_never_leak_api_key() {
    for (status_line, expected_code) in [
        ("401 Unauthorized", 401u16),
        ("500 Internal Server Error", 500u16),
    ] {
        // Deliberately echo the secret in the server error body to verify redaction.
        let body = r#"{"error":"invalid token test-secret-123 rejected"}"#.to_string();
        let (base_url, _cap_rx) =
            spawn_mock_http_server(status_line, "application/json", body, Duration::ZERO).await;

        let cfg = Config {
            provider: SttProvider::Groq,
            api_key: "test-secret-123".to_string(),
            endpoint_url: Some(format!("{base_url}/openai/v1/audio/transcriptions")),
            ..Config::default()
        };

        let client = SttClient::new_with_env(&cfg, |_| None).expect("build client");
        let wav = TempAudioFile::new_wav("http-err");
        let err = client
            .transcribe(
                SttRequest {
                    audio: wav.upload(),
                    prompt: String::new(),
                    language: "ru".to_string(),
                },
                CancellationToken::new(),
            )
            .await
            .expect_err("non-200 must error");

        match &err {
            VoxError::SttHttp { status, .. } => assert_eq!(*status, expected_code),
            other => panic!(
                "expected VoxError::SttHttp {{ status: {expected_code}, .. }}, got {other:?}"
            ),
        }
        let rendered = err.to_string();
        assert!(
            !rendered.contains("test-secret-123"),
            "error string leaked API key: {rendered}"
        );
    }
}

#[tokio::test]
async fn http_200_with_html_captive_portal_returns_stt_parse_error() {
    let (base_url, _cap_rx) = spawn_mock_http_server(
        "200 OK",
        "text/html",
        "<html>captive portal</html>".to_string(),
        Duration::ZERO,
    )
    .await;

    let cfg = Config {
        provider: SttProvider::Local,
        api_key: String::new(),
        endpoint_url: Some(format!("{base_url}/inference")),
        ..Config::default()
    };

    let client = SttClient::new_with_env(&cfg, |_| None).expect("build client");
    let wav = TempAudioFile::new_wav("html");
    let err = client
        .transcribe(
            SttRequest {
                audio: wav.upload(),
                prompt: String::new(),
                language: "ru".to_string(),
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("HTML 200 must return SttParse error");

    assert!(
        matches!(err, VoxError::SttParse(_)),
        "expected VoxError::SttParse, got {err:?}"
    );
}

#[test]
fn filter_transcript_drops_silence_and_hallucinations_while_keeping_tech_speech() {
    // High no_speech_prob dropped
    assert_eq!(
        filter_transcript(
            "привет мир",
            &[SegmentProb {
                no_speech_prob: 0.85
            }]
        ),
        None
    );
    assert_eq!(
        filter_transcript(
            "привет мир",
            &[
                SegmentProb {
                    no_speech_prob: 0.91
                },
                SegmentProb {
                    no_speech_prob: 0.88
                }
            ]
        ),
        None
    );

    // Known RU & EN Whisper hallucinations dropped
    for phrase in [
        "Субтитры создавал DimaTorzok",
        "Продолжение следует...",
        "Спасибо за просмотр!",
        "Thank you for watching.",
        "Подписывайтесь на канал!",
        "Редактор субтитров А.Синецкая",
        "   ",
    ] {
        assert_eq!(
            filter_transcript(
                phrase,
                &[SegmentProb {
                    no_speech_prob: 0.1
                }]
            ),
            None,
            "hallucination phrase was not dropped: {phrase}"
        );
    }

    // Genuine mixed RU+EN technical speech preserved and whitespace-normalized
    let kept = filter_transcript(
        "  поправь   sink_input_attached\nв phonemic  ",
        &[SegmentProb {
            no_speech_prob: 0.15,
        }],
    );
    assert_eq!(
        kept.as_deref(),
        Some("поправь sink_input_attached в phonemic")
    );
}

#[tokio::test]
async fn transcribe_cancels_cleanly_during_delayed_mock_response() {
    let (base_url, _cap_rx) = spawn_mock_http_server(
        "200 OK",
        "application/json",
        r#"{"text": "too late"}"#.to_string(),
        Duration::from_secs(5),
    )
    .await;

    let cfg = Config {
        provider: SttProvider::Local,
        api_key: String::new(),
        endpoint_url: Some(format!("{base_url}/inference")),
        ..Config::default()
    };

    let client = SttClient::new_with_env(&cfg, |_| None).expect("build client");
    let wav = TempAudioFile::new_wav("cancel");
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        cancel_trigger.cancel();
    });

    let err = tokio::time::timeout(
        Duration::from_secs(2),
        client.transcribe(
            SttRequest {
                audio: wav.upload(),
                prompt: String::new(),
                language: "ru".to_string(),
            },
            cancel,
        ),
    )
    .await
    .expect("cancellation must complete quickly")
    .expect_err("cancelled request must error");

    assert!(
        matches!(err, VoxError::Cancelled),
        "expected VoxError::Cancelled, got {err:?}"
    );
}

#[tokio::test]
async fn openai_provider_gpt4o_transcribe_uses_json_response_format_and_bearer_auth() {
    // Verify model -> response_format routing for OpenAI gpt-4o vs Whisper models
    assert_eq!(response_format_for_model("gpt-4o-mini-transcribe"), "json");
    assert_eq!(response_format_for_model("gpt-4o-transcribe"), "json");
    assert_eq!(response_format_for_model("GPT-4o-mini-transcribe"), "json");
    assert_eq!(
        response_format_for_model("whisper-large-v3-turbo"),
        "verbose_json"
    );
    assert_eq!(response_format_for_model("whisper-1"), "verbose_json");

    // Negative check: OpenAI without API key must fail cleanly at client creation
    let missing_key_cfg = Config {
        provider: SttProvider::OpenAi,
        api_key: String::new(),
        model: String::new(),
        ..Config::default()
    };
    let missing_err = SttClient::new_with_env(&missing_key_cfg, |_| None)
        .expect_err("openai without key must error");
    assert!(matches!(missing_err, VoxError::Config(_)));

    let (base_url, cap_rx) = spawn_mock_http_server(
        "200 OK",
        "application/json",
        r#"{"text": "  open ai transcribe works  "}"#.to_string(),
        Duration::ZERO,
    )
    .await;

    let cfg = Config {
        provider: SttProvider::OpenAi,
        api_key: "vox_test_openai_999".to_string(),
        endpoint_url: Some(format!("{base_url}/v1/audio/transcriptions")),
        // Empty model verifies SttProvider::OpenAi::default_model() -> gpt-4o-mini-transcribe
        model: String::new(),
        language: "en".to_string(),
        ..Config::default()
    };

    let client = SttClient::new_with_env(&cfg, |_| None).expect("build openai client");
    let wav = TempAudioFile::new_wav("openai");
    let res = client
        .transcribe(
            SttRequest {
                audio: wav.upload(),
                prompt: "voxlink, PipeWire".to_string(),
                language: "en".to_string(),
            },
            CancellationToken::new(),
        )
        .await
        .expect("transcribe openai");

    assert_eq!(res.text, "open ai transcribe works");
    assert!(!res.dropped_as_silence);
    assert_eq!(res.provider_label, "openai");

    let captured = cap_rx.await.expect("captured openai request");
    assert!(
        captured
            .request_line
            .starts_with("POST /v1/audio/transcriptions")
    );
    assert_eq!(
        captured.headers.get("authorization").map(String::as_str),
        Some("Bearer vox_test_openai_999")
    );
    let body_str = String::from_utf8_lossy(&captured.body);
    assert!(
        body_str.contains("name=\"model\"") && body_str.contains("gpt-4o-mini-transcribe"),
        "missing default gpt-4o-mini-transcribe model in body: {body_str}"
    );
    assert!(
        body_str.contains("name=\"response_format\"\r\n\r\njson\r\n"),
        "expected response_format=json for gpt-4o-mini-transcribe, got body: {body_str}"
    );
    assert!(
        !body_str.contains("verbose_json"),
        "gpt-4o-mini-transcribe must NOT send verbose_json: {body_str}"
    );
    assert!(body_str.contains("name=\"file\""));
}

#[tokio::test]
async fn stt_auto_language_omits_language_multipart_field() {
    let (base_url, cap_rx) = spawn_mock_http_server(
        "200 OK",
        "application/json",
        r#"{"text": "auto detected speech", "segments": [{"no_speech_prob": 0.05}]}"#.to_string(),
        Duration::ZERO,
    )
    .await;

    let cfg = Config {
        provider: SttProvider::Groq,
        api_key: "vox_test_auto_lang_key".to_string(),
        endpoint_url: Some(format!("{base_url}/v1/audio/transcriptions")),
        model: "whisper-large-v3-turbo".to_string(),
        language: "auto".to_string(),
        ..Config::default()
    };

    let client = SttClient::new_with_env(&cfg, |_| None).expect("build groq client");
    let wav = TempAudioFile::new_wav("auto-lang");
    let res = client
        .transcribe(
            SttRequest {
                audio: wav.upload(),
                prompt: String::new(),
                language: "AUTO".to_string(),
            },
            CancellationToken::new(),
        )
        .await
        .expect("transcribe auto");

    assert_eq!(res.text, "auto detected speech");
    let captured = cap_rx.await.expect("captured auto request");
    let body_str = String::from_utf8_lossy(&captured.body);
    assert!(
        !body_str.contains("name=\"language\""),
        "language='auto' must omit the language multipart field, got: {body_str}"
    );
}

#[tokio::test]
async fn http_429_rate_limit_returns_stt_http_429_and_redacts_api_key() {
    let secret = "vox_test_rate_limit_secret_xyz";
    let (base_url, _cap_rx) = spawn_mock_http_server(
        "429 Too Many Requests",
        "application/json",
        format!(r#"{{"error":{{"message":"rate limit exceeded for key {secret}"}}}}"#),
        Duration::ZERO,
    )
    .await;

    let cfg = Config {
        provider: SttProvider::Groq,
        api_key: secret.to_string(),
        endpoint_url: Some(format!("{base_url}/openai/v1/audio/transcriptions")),
        model: "whisper-large-v3-turbo".to_string(),
        language: "en".to_string(),
        ..Config::default()
    };

    let client = SttClient::new_with_env(&cfg, |_| None).expect("build groq client");
    let wav = TempAudioFile::new_wav("rate-limit");
    let err = client
        .transcribe(
            SttRequest {
                audio: wav.upload(),
                prompt: String::new(),
                language: "en".to_string(),
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("HTTP 429 must return error");

    match &err {
        VoxError::SttHttp { status, message } => {
            assert_eq!(*status, 429);
            assert!(
                message.contains("[REDACTED]"),
                "expected [REDACTED] in 429 message, got: {message}"
            );
            assert!(
                !message.contains(secret),
                "429 message leaked raw API key: {message}"
            );
        }
        other => panic!("expected VoxError::SttHttp(429), got {other:?}"),
    }
    let display = err.to_string();
    assert!(
        !display.contains(secret),
        "error display leaked raw key: {display}"
    );
}

#[tokio::test]
async fn stt_handles_missing_segments_whitespace_only_and_six_script_utf8() {
    // 1. Missing segments + whitespace-only text -> dropped as silence
    let (ws_url, _ws_rx) = spawn_mock_http_server(
        "200 OK",
        "application/json",
        r#"{"text": "   \n\t  "}"#.to_string(),
        Duration::ZERO,
    )
    .await;
    let ws_cfg = Config {
        provider: SttProvider::Groq,
        api_key: "vox_test_ws_key".to_string(),
        endpoint_url: Some(format!("{ws_url}/openai/v1/audio/transcriptions")),
        model: "whisper-large-v3-turbo".to_string(),
        language: "en".to_string(),
        ..Config::default()
    };
    let ws_client = SttClient::new_with_env(&ws_cfg, |_| None).expect("build ws client");
    let ws_wav = TempAudioFile::new_wav("ws-only");
    let ws_res = ws_client
        .transcribe(
            SttRequest {
                audio: ws_wav.upload(),
                prompt: String::new(),
                language: "en".to_string(),
            },
            CancellationToken::new(),
        )
        .await
        .expect("transcribe whitespace response");
    assert!(ws_res.dropped_as_silence);
    assert!(ws_res.text.is_empty());

    // 2. Multi-script UTF-8 round-trip with language="zh"
    let expected = "Привет, España, Übersicht, résumé, 中文语音输入";
    let (utf8_url, utf8_rx) = spawn_mock_http_server(
        "200 OK",
        "application/json",
        format!(r#"{{"text": "{expected}"}}"#),
        Duration::ZERO,
    )
    .await;
    let utf8_cfg = Config {
        provider: SttProvider::Groq,
        api_key: "vox_test_utf8_key".to_string(),
        endpoint_url: Some(format!("{utf8_url}/openai/v1/audio/transcriptions")),
        model: "whisper-large-v3-turbo".to_string(),
        language: "zh".to_string(),
        ..Config::default()
    };
    let utf8_client = SttClient::new_with_env(&utf8_cfg, |_| None).expect("build utf8 client");
    let utf8_wav = TempAudioFile::new_wav("six-script");
    let utf8_res = utf8_client
        .transcribe(
            SttRequest {
                audio: utf8_wav.upload(),
                prompt: String::new(),
                language: "zh".to_string(),
            },
            CancellationToken::new(),
        )
        .await
        .expect("transcribe multi-script utf8");
    assert!(!utf8_res.dropped_as_silence);
    assert_eq!(utf8_res.text, expected);

    let captured = utf8_rx.await.expect("captured utf8 request");
    let body_str = String::from_utf8_lossy(&captured.body);
    assert!(
        body_str.contains("name=\"language\"\r\n\r\nzh\r\n"),
        "expected language=zh multipart field, got: {body_str}"
    );
}

#[test]
fn stt_client_rejects_parakeet_provider_cleanly() {
    let cfg = Config {
        provider: SttProvider::Parakeet,
        ..Config::default()
    };

    let err = SttClient::new_with_env(&cfg, |_| None)
        .expect_err("HTTP SttClient must reject SttProvider::Parakeet");
    assert!(
        matches!(err, VoxError::Config(ref msg) if msg.contains("Parakeet")),
        "expected VoxError::Config mentioning Parakeet, got: {err:?}"
    );
}

#[test]
fn format_whisper_prompt_anchors_non_latin_scripts_and_keeps_latin_intact() {
    let ru = format_whisper_prompt("agy, PipeWire, Wayland.", "ru");
    assert_eq!(
        ru,
        "Обычная русская речь. Термины: agy, PipeWire, Wayland. Продолжаем по-русски."
    );
    assert!(!ru.contains(".."), "must never produce double dots: {ru}");
    // Idempotent when called on an already-anchored prompt
    assert_eq!(format_whisper_prompt(&ru, "ru"), ru);

    let uk = format_whisper_prompt("PipeWire, Niri", "uk-UA");
    assert!(uk.starts_with("Звичайна українська мова. Терміни: "));
    assert!(uk.contains("PipeWire, Niri"));
    assert!(uk.ends_with(". Продовжуємо українською."));

    let zh = format_whisper_prompt("PipeWire。", "zh");
    assert_eq!(zh, "普通话语音转录。术语：PipeWire。继续使用中文。");

    assert_eq!(
        format_whisper_prompt("agy, PipeWire", "en"),
        "agy, PipeWire"
    );
    assert_eq!(
        format_whisper_prompt("agy, PipeWire", "auto"),
        "agy, PipeWire"
    );
    assert_eq!(format_whisper_prompt("   ", "ru"), "");

    let huge = "snake_case_identifier_token, ".repeat(80);
    let capped = format_whisper_prompt(&huge, "ru");
    assert!(
        capped.chars().count() <= 360,
        "non-Latin prompt must stay well under Whisper 224-token window, got {} chars",
        capped.chars().count()
    );
    assert!(capped.starts_with("Обычная русская речь. Термины: "));
    assert!(capped.ends_with(". Продолжаем по-русски."));
}

#[tokio::test]
async fn groq_drops_english_thank_you_hallucination_on_ru_over_http() {
    let body = r#"{
        "text": "Thank you.",
        "segments": [{"no_speech_prob": 0.14}]
    }"#
    .to_string();
    let (base_url, _cap_rx) =
        spawn_mock_http_server("200 OK", "application/json", body, Duration::ZERO).await;

    let cfg = Config {
        provider: SttProvider::Groq,
        api_key: "test-secret-ru-halluc".to_string(),
        endpoint_url: Some(format!("{base_url}/openai/v1/audio/transcriptions")),
        model: "whisper-large-v3-turbo".to_string(),
        language: "ru".to_string(),
        ..Config::default()
    };

    let client = SttClient::new_with_env(&cfg, |_| None).expect("build groq client");
    let wav = TempAudioFile::new_wav("ru-halluc");
    let res = client
        .transcribe(
            SttRequest {
                audio: wav.upload(),
                prompt: "agy, PipeWire".to_string(),
                language: "ru".to_string(),
            },
            CancellationToken::new(),
        )
        .await
        .expect("transcribe groq");

    assert!(res.dropped_as_silence);
    assert!(res.text.is_empty());
}

#[test]
fn filter_transcript_for_language_drops_english_silence_hallucinations_on_ru() {
    let low_no_speech = [SegmentProb {
        no_speech_prob: 0.12,
    }];
    let medium_no_speech = [SegmentProb {
        no_speech_prob: 0.65,
    }];

    for phantom in ["Thank you", "Thank you.", "Thanks!", "you", "Bye."] {
        assert_eq!(
            filter_transcript_for_language(phantom, &low_no_speech, "ru"),
            None,
            "stray EN hallucination '{phantom}' must be dropped for language=ru"
        );
        assert_eq!(
            filter_transcript_for_language(phantom, &medium_no_speech, "en"),
            None,
            "stray EN hallucination '{phantom}' with high no_speech_prob must be dropped for en"
        );
    }

    // Genuine English "Thank you" with confident speech stays intact
    assert_eq!(
        filter_transcript_for_language("Thank you", &low_no_speech, "en").as_deref(),
        Some("Thank you")
    );
    // Genuine Russian speech containing Latin terms stays intact
    assert_eq!(
        filter_transcript_for_language("Пилим фикс в PipeWire и пушим", &low_no_speech, "ru")
            .as_deref(),
        Some("Пилим фикс в PipeWire и пушим")
    );
}
