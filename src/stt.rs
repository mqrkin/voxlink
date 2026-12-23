use std::fmt;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::audio::UploadAudio;
use crate::config::{Config, SttProvider};
use crate::error::VoxError;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const NO_SPEECH_DROP_THRESHOLD: f32 = 0.85;
const MAX_ERR_BODY_CHARS: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct SegmentProb {
    #[serde(default)]
    pub no_speech_prob: f32,
}

#[derive(Debug)]
pub struct SttRequest {
    pub audio: UploadAudio,
    pub prompt: String,
    pub language: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SttResult {
    pub text: String,
    pub latency_ms: u64,
    pub dropped_as_silence: bool,
    pub provider_label: String,
}

#[derive(Debug, Deserialize)]
struct SttWireResponse {
    text: String,
    #[serde(default)]
    segments: Vec<SegmentProb>,
}

pub struct SttClient {
    http: reqwest::Client,
    provider: SttProvider,
    endpoint: String,
    model: String,
    api_key: Option<String>,
}

impl fmt::Debug for SttClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SttClient")
            .field("provider", &self.provider)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl SttClient {
    pub fn new(config: &Config) -> Result<Self, VoxError> {
        Self::new_with_env(config, |name| std::env::var(name).ok())
    }

    pub fn new_with_env<F>(config: &Config, env_get: F) -> Result<Self, VoxError>
    where
        F: Fn(&str) -> Option<String>,
    {
        if config.provider == SttProvider::Parakeet {
            return Err(VoxError::Config(
                "SttProvider::Parakeet uses the built-in offline engine, not HTTP SttClient"
                    .to_string(),
            ));
        }

        let api_key = config.resolve_api_key_with_env(env_get);
        if matches!(config.provider, SttProvider::Groq | SttProvider::OpenAi) && api_key.is_none() {
            return Err(VoxError::Config(format!(
                "API key is required for STT provider '{}'",
                config.provider.as_str()
            )));
        }

        let endpoint = config.effective_endpoint().to_string();
        let model = if config.model.trim().is_empty() {
            config.provider.default_model().to_string()
        } else {
            config.model.trim().to_string()
        };

        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|err| VoxError::Config(format!("failed to build HTTP client: {err}")))?;

        Ok(Self {
            http,
            provider: config.provider,
            endpoint,
            model,
            api_key,
        })
    }

    pub async fn transcribe(
        &self,
        req: SttRequest,
        cancel: CancellationToken,
    ) -> Result<SttResult, VoxError> {
        if cancel.is_cancelled() {
            return Err(VoxError::Cancelled);
        }

        let started = Instant::now();
        let bytes = tokio::fs::read(&req.audio.path).await?;

        let file_name = req
            .audio
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("audio.wav")
            .to_string();

        let file_part = Part::bytes(bytes)
            .file_name(file_name)
            .mime_str(req.audio.mime)
            .map_err(|err| VoxError::Audio(format!("invalid upload mime type: {err}")))?;

        let response_format = response_format_for_model(&self.model);
        let mut form = Form::new()
            .part("file", file_part)
            .text("model", self.model.clone())
            .text("temperature", "0")
            .text("response_format", response_format);

        let lang = req.language.trim();
        if !lang.is_empty() && !lang.eq_ignore_ascii_case("auto") {
            form = form.text("language", lang.to_string());
        }

        let prompt = req.prompt.trim();
        if !prompt.is_empty() {
            form = form.text("prompt", prompt.to_string());
        }

        let mut builder = self.http.post(&self.endpoint).multipart(form);
        if let Some(key) = self.api_key.as_deref() {
            builder = builder.bearer_auth(key);
        }

        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(VoxError::Cancelled),
            res = builder.send() => res.map_err(|err| VoxError::SttHttp {
                status: 0,
                message: self.redact_secret(&err.without_url().to_string()),
            })?,
        };

        let status = response.status();
        let body = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(VoxError::Cancelled),
            res = response.text() => res.map_err(|err| VoxError::SttHttp {
                status: status.as_u16(),
                message: self.redact_secret(&err.without_url().to_string()),
            })?,
        };

        if !status.is_success() {
            let snippet = truncate_chars(body.trim(), MAX_ERR_BODY_CHARS);
            let safe_msg = self.redact_secret(&snippet);
            return Err(VoxError::SttHttp {
                status: status.as_u16(),
                message: if safe_msg.is_empty() {
                    status
                        .canonical_reason()
                        .unwrap_or("HTTP error")
                        .to_string()
                } else {
                    safe_msg
                },
            });
        }

        let parsed: SttWireResponse = serde_json::from_str(&body).map_err(|err| {
            let preview = self.redact_secret(&truncate_chars(body.trim(), 120));
            VoxError::SttParse(format!("invalid JSON response ({err}): {preview}"))
        })?;

        let latency_ms = started.elapsed().as_millis() as u64;
        let provider_label = self.provider.as_str().to_string();

        match filter_transcript(&parsed.text, &parsed.segments) {
            Some(text) => Ok(SttResult {
                text,
                latency_ms,
                dropped_as_silence: false,
                provider_label,
            }),
            None => Ok(SttResult {
                text: String::new(),
                latency_ms,
                dropped_as_silence: true,
                provider_label,
            }),
        }
    }

    fn redact_secret(&self, raw: &str) -> String {
        match self.api_key.as_deref() {
            Some(key) if !key.is_empty() => raw.replace(key, "[REDACTED]"),
            _ => raw.to_string(),
        }
    }
}

pub fn response_format_for_model(model: &str) -> &'static str {
    let lower = model.trim().to_ascii_lowercase();
    if lower.starts_with("gpt-4o") {
        "json"
    } else {
        "verbose_json"
    }
}

pub fn filter_transcript(raw_text: &str, segments: &[SegmentProb]) -> Option<String> {
    let normalized = raw_text.split_whitespace().collect::<Vec<_>>().join(" ");

    if normalized.is_empty() {
        return None;
    }

    if !segments.is_empty() {
        let min_no_speech = segments
            .iter()
            .map(|s| s.no_speech_prob)
            .fold(f32::INFINITY, f32::min);
        if min_no_speech >= NO_SPEECH_DROP_THRESHOLD {
            return None;
        }
    }

    if hallucination_regex().is_match(&normalized) {
        return None;
    }

    Some(normalized)
}

fn hallucination_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:субтитры\s+(?:сделал|создавал|добавил|подогнал|подготовил|сделаны)|редактор\s+субтитров|корректор\s+[а-яё]|.*dimatorzok.*|продолжение\s+следует[.…!\s]*$|спасибо\s+за\s+просмотр[.…!\s]*$|подписывайтесь\s+на\s+канал[.…!\s]*$|thank\s+you\s+for\s+watching[.…!\s]*$|thanks\s+for\s+watching[.…!\s]*$|please\s+subscribe(?:\s+to\s+(?:my|the)\s+channel)?[.…!\s]*$|subtitles\s+by\b)",
        )
        .expect("valid hallucination regex")
    })
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}
