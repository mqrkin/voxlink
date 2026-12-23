use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[cfg(feature = "parakeet")]
use std::sync::Mutex;
use std::time::Duration;
#[cfg(feature = "parakeet")]
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::VoxError;
#[cfg(feature = "parakeet")]
use crate::stt::filter_transcript;
use crate::stt::{SttRequest, SttResult};

pub const DEFAULT_MODEL_BASE_URL: &str =
    "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/main";

pub const MAX_HOTWORDS: usize = 80;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const PROGRESS_CHUNK_STRIDE: u64 = 256 * 1024;
const HASH_READ_BUF_BYTES: usize = 128 * 1024;
#[cfg(feature = "parakeet")]
const HOTWORD_BOOST_ALPHA: f32 = 1.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelArtifact {
    pub filename: &'static str,
    pub expected_bytes: u64,
    pub sha256: &'static str,
}

pub const MODEL_FILES: &[ModelArtifact] = &[
    ModelArtifact {
        filename: "encoder-model.int8.onnx",
        expected_bytes: 636_386_400,
        sha256: "9aae7296cc0207f48dab8f983a8a359ec21cf7bdc224d0e70af1a817681cc441",
    },
    ModelArtifact {
        filename: "decoder_joint-model.int8.onnx",
        expected_bytes: 23_543_873,
        sha256: "4a4a463225c6fb65618ce2d26b4a38e825a372a170b7dcbc1cd23a3e6d6dc5b0",
    },
    ModelArtifact {
        filename: "vocab.txt",
        expected_bytes: 93_939,
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModelStatus {
    pub installed: bool,
    pub model_dir: PathBuf,
    pub bytes_on_disk: u64,
    pub total_bytes: u64,
    pub downloading: bool,
    pub downloaded_bytes: u64,
    pub error: Option<String>,
}

struct PartFileGuard {
    path: PathBuf,
    active: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn default_model_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join("voxlink")
                .join("models")
                .join("parakeet-tdt-0.6b-v3-int8");
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("voxlink")
        .join("models")
        .join("parakeet-tdt-0.6b-v3-int8")
}

/// Fast O(1) existence and exact byte-size check for status polling (never hashes weights on disk).
pub fn inspect_model_dir(dir: &Path) -> ModelStatus {
    inspect_model_dir_with(dir, MODEL_FILES)
}

pub fn inspect_model_dir_with(dir: &Path, artifacts: &[ModelArtifact]) -> ModelStatus {
    let total_bytes: u64 = artifacts.iter().map(|a| a.expected_bytes).sum();
    let mut bytes_on_disk: u64 = 0;
    let mut all_valid = !artifacts.is_empty();

    for artifact in artifacts {
        match fs::metadata(dir.join(artifact.filename)) {
            Ok(meta) if meta.is_file() => {
                let len = meta.len();
                bytes_on_disk = bytes_on_disk.saturating_add(len);
                if len != artifact.expected_bytes {
                    all_valid = false;
                }
            }
            _ => {
                all_valid = false;
            }
        }
    }

    ModelStatus {
        installed: all_valid,
        model_dir: dir.to_path_buf(),
        bytes_on_disk,
        total_bytes,
        downloading: false,
        downloaded_bytes: if all_valid { total_bytes } else { 0 },
        error: None,
    }
}

/// Removes only known Parakeet model files and `.part` leftovers, leaving any unrelated user files intact.
pub fn delete_model_dir(dir: &Path) -> Result<u64, VoxError> {
    if !dir.exists() {
        return Ok(0);
    }

    let mut freed_bytes: u64 = 0;
    for artifact in MODEL_FILES {
        for candidate in [
            dir.join(artifact.filename),
            dir.join(format!(".{}.part", artifact.filename)),
        ] {
            match fs::metadata(&candidate) {
                Ok(meta) if meta.is_file() => {
                    let len = meta.len();
                    match fs::remove_file(&candidate) {
                        Ok(()) => freed_bytes = freed_bytes.saturating_add(len),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(err) => return Err(VoxError::Io(err)),
                    }
                }
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(VoxError::Io(err)),
            }
        }
    }

    if let Ok(mut entries) = fs::read_dir(dir)
        && entries.next().is_none()
    {
        let _ = fs::remove_dir(dir);
    }

    Ok(freed_bytes)
}

pub async fn download_model<F>(
    target_dir: &Path,
    cancel: CancellationToken,
    on_progress: F,
) -> Result<ModelStatus, VoxError>
where
    F: Fn(u64, u64) + Send + Sync,
{
    download_model_with_artifacts(
        DEFAULT_MODEL_BASE_URL,
        target_dir,
        MODEL_FILES,
        cancel,
        on_progress,
    )
    .await
}

pub async fn download_model_with_artifacts<F>(
    base_url: &str,
    target_dir: &Path,
    artifacts: &[ModelArtifact],
    cancel: CancellationToken,
    on_progress: F,
) -> Result<ModelStatus, VoxError>
where
    F: Fn(u64, u64) + Send + Sync,
{
    if cancel.is_cancelled() {
        return Err(VoxError::Cancelled);
    }

    fs::create_dir_all(target_dir)?;
    fs::set_permissions(target_dir, fs::Permissions::from_mode(0o700))?;

    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()
        .map_err(|err| VoxError::Config(format!("failed to build model HTTP client: {err}")))?;

    let base = base_url.trim_end_matches('/');
    let total_bytes: u64 = artifacts.iter().map(|a| a.expected_bytes).sum();
    let mut completed_bytes: u64 = 0;

    for artifact in artifacts {
        if cancel.is_cancelled() {
            return Err(VoxError::Cancelled);
        }

        let final_path = target_dir.join(artifact.filename);
        if is_valid_existing_file(&final_path, artifact, &cancel).await? {
            completed_bytes = completed_bytes.saturating_add(artifact.expected_bytes);
            on_progress(completed_bytes, total_bytes);
            continue;
        }

        let url = format!("{base}/{}", artifact.filename);
        let mut response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(VoxError::Cancelled),
            res = client.get(&url).send() => res.map_err(|err| VoxError::SttHttp {
                status: 0,
                message: format!("model download failed for {}: {}", artifact.filename, err.without_url()),
            })?,
        };

        let status = response.status();
        if !status.is_success() {
            return Err(VoxError::SttHttp {
                status: status.as_u16(),
                message: format!(
                    "model download HTTP {} for {}",
                    status.as_u16(),
                    artifact.filename
                ),
            });
        }

        let part_path = target_dir.join(format!(".{}.part", artifact.filename));
        let mut part_guard = PartFileGuard::new(part_path.clone());

        let mut file = tokio::fs::File::create(&part_path).await?;
        let mut hasher = Sha256::new();
        let mut written_bytes: u64 = 0;
        let mut last_reported_bytes: u64 = 0;

        loop {
            let chunk_opt = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    drop(file);
                    drop(part_guard);
                    return Err(VoxError::Cancelled);
                }
                chunk = response.chunk() => chunk.map_err(|err| VoxError::SttHttp {
                    status: status.as_u16(),
                    message: format!("stream error downloading {}: {}", artifact.filename, err.without_url()),
                })?,
            };

            let Some(chunk) = chunk_opt else {
                break;
            };

            hasher.update(&chunk);
            file.write_all(&chunk).await?;
            written_bytes = written_bytes.saturating_add(chunk.len() as u64);

            if written_bytes.saturating_sub(last_reported_bytes) >= PROGRESS_CHUNK_STRIDE {
                last_reported_bytes = written_bytes;
                on_progress(completed_bytes.saturating_add(written_bytes), total_bytes);
            }
        }

        file.flush().await?;
        file.sync_all().await?;
        drop(file);

        if written_bytes != artifact.expected_bytes {
            return Err(VoxError::Config(format!(
                "downloaded size mismatch for {}: expected {} bytes, got {} bytes",
                artifact.filename, artifact.expected_bytes, written_bytes
            )));
        }

        let actual_sha = encode_hex(&hasher.finalize());
        if !actual_sha.eq_ignore_ascii_case(artifact.sha256) {
            return Err(VoxError::Config(format!(
                "SHA-256 verification failed for {}: expected {}, got {}",
                artifact.filename, artifact.sha256, actual_sha
            )));
        }

        fs::rename(&part_path, &final_path)?;
        part_guard.disarm();

        completed_bytes = completed_bytes.saturating_add(artifact.expected_bytes);
        on_progress(completed_bytes, total_bytes);
    }

    Ok(inspect_model_dir_with(target_dir, artifacts))
}

async fn is_valid_existing_file(
    path: &Path,
    artifact: &ModelArtifact,
    cancel: &CancellationToken,
) -> Result<bool, VoxError> {
    let meta = match fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        _ => return Ok(false),
    };
    if meta.len() != artifact.expected_bytes {
        return Ok(false);
    }

    let path_owned = path.to_path_buf();
    let expected_sha = artifact.sha256;
    let cancel_bg = cancel.clone();

    let hash_res =
        tokio::task::spawn_blocking(move || -> Result<Option<String>, std::io::Error> {
            let file = File::open(&path_owned)?;
            let mut reader = BufReader::with_capacity(HASH_READ_BUF_BYTES, file);
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; HASH_READ_BUF_BYTES];

            loop {
                if cancel_bg.is_cancelled() {
                    return Ok(None);
                }
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }

            Ok(Some(encode_hex(&hasher.finalize())))
        })
        .await
        .map_err(|err| VoxError::Audio(format!("hash verification task failed: {err}")))?;

    match hash_res {
        Ok(Some(actual_sha)) => Ok(actual_sha.eq_ignore_ascii_case(expected_sha)),
        Ok(None) => Err(VoxError::Cancelled),
        Err(_) => Ok(false),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn extract_hotwords(prompt: &str, custom_glossary: &[String], max_terms: usize) -> Vec<String> {
    if max_terms == 0 {
        return Vec::new();
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();

    for raw in custom_glossary {
        let cleaned = clean_glossary_term(raw);
        if cleaned.is_empty() || !cleaned.chars().any(char::is_alphanumeric) {
            continue;
        }
        if seen.insert(cleaned.to_lowercase()) {
            out.push(cleaned);
            if out.len() >= max_terms {
                return out;
            }
        }
    }

    for segment in prompt.split([',', ';', '\n', '\r']) {
        for raw_tok in segment.split_whitespace() {
            let cleaned = clean_prompt_token(raw_tok);
            if cleaned.chars().count() < 3
                || !cleaned.chars().any(char::is_alphanumeric)
                || is_prompt_boilerplate(&cleaned)
            {
                continue;
            }
            if seen.insert(cleaned.to_lowercase()) {
                out.push(cleaned);
                if out.len() >= max_terms {
                    return out;
                }
            }
        }
    }

    out
}

fn clean_glossary_term(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '"' | '\'' | '`'))
        .trim()
        .to_string()
}

fn clean_prompt_token(raw: &str) -> String {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            ':' | ','
                | ';'
                | '.'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | '\''
                | '`'
                | '!'
                | '?'
        )
    })
    .to_string()
}

fn is_prompt_boilerplate(token: &str) -> bool {
    matches!(
        token.to_ascii_lowercase().as_str(),
        "repository"
            | "repo"
            | "branch"
            | "changed"
            | "files"
            | "file"
            | "terms"
            | "glossary"
            | "context"
            | "symbols"
            | "the"
            | "and"
            | "for"
            | "with"
            | "from"
            | "this"
            | "that"
    )
}

#[cfg(feature = "parakeet")]
fn get_or_init_ort_env() -> Result<parakeet_rs::ort::environment::Environment, VoxError> {
    static ORT_ENV: Mutex<Option<parakeet_rs::ort::environment::Environment>> = Mutex::new(None);
    let mut guard = ORT_ENV
        .lock()
        .map_err(|_| VoxError::Audio("ONNX Runtime environment lock poisoned".to_string()))?;
    if let Some(env) = guard.as_ref() {
        return Ok(env.clone());
    }
    let env = parakeet_rs::ort::init().build().map_err(|err| {
        VoxError::Audio(format!(
            "failed to initialize ONNX Runtime environment: {err}"
        ))
    })?;
    *guard = Some(env.clone());
    Ok(env)
}

#[derive(Default)]
pub struct ParakeetEngine {
    #[cfg(feature = "parakeet")]
    loaded: Mutex<Option<(PathBuf, parakeet_rs::ParakeetTDT)>>,
    #[cfg(not(feature = "parakeet"))]
    _private: (),
}

impl ParakeetEngine {
    pub fn is_loaded(&self) -> bool {
        #[cfg(feature = "parakeet")]
        {
            self.loaded
                .lock()
                .map(|guard| guard.is_some())
                .unwrap_or(false)
        }
        #[cfg(not(feature = "parakeet"))]
        {
            false
        }
    }

    pub fn unload(&self) {
        #[cfg(feature = "parakeet")]
        {
            if let Ok(mut guard) = self.loaded.lock() {
                *guard = None;
            }
        }
    }

    pub fn transcribe(
        &self,
        model_dir: &Path,
        req: SttRequest,
        custom_glossary: &[String],
        cancel: CancellationToken,
    ) -> Result<SttResult, VoxError> {
        #[cfg(feature = "parakeet")]
        {
            use parakeet_rs::{ExecutionConfig, ParakeetTDT, TimestampMode, Transcriber};

            if cancel.is_cancelled() {
                return Err(VoxError::Cancelled);
            }

            if !inspect_model_dir(model_dir).installed {
                return Err(VoxError::Config(
                    "Parakeet offline model is not downloaded yet — run `voxlink model download` or download it in Settings"
                        .to_string(),
                ));
            }

            let mut guard = self
                .loaded
                .lock()
                .map_err(|_| VoxError::Audio("Parakeet engine lock poisoned".to_string()))?;

            if cancel.is_cancelled() {
                return Err(VoxError::Cancelled);
            }

            let needs_load = match guard.as_ref() {
                Some((loaded_dir, _)) => loaded_dir != model_dir,
                None => true,
            };

            if needs_load {
                *guard = None;
                let env = get_or_init_ort_env()?;
                let config = ExecutionConfig::new().with_environment(env);
                let model =
                    ParakeetTDT::from_pretrained(model_dir, Some(config)).map_err(|err| {
                        VoxError::Audio(format!("failed to load Parakeet offline model: {err}"))
                    })?;
                *guard = Some((model_dir.to_path_buf(), model));
            }

            let (_, model) = guard
                .as_mut()
                .ok_or_else(|| VoxError::Audio("Parakeet model unavailable".to_string()))?;

            let hotwords = extract_hotwords(&req.prompt, custom_glossary, MAX_HOTWORDS);
            let hotword_refs: Vec<&str> = hotwords.iter().map(String::as_str).collect();
            model.set_hotwords(&hotword_refs, HOTWORD_BOOST_ALPHA);

            if cancel.is_cancelled() {
                return Err(VoxError::Cancelled);
            }

            let started = Instant::now();
            let res = model
                .transcribe_file(&req.audio.path, Some(TimestampMode::Words))
                .map_err(|err| VoxError::Audio(format!("Parakeet transcription failed: {err}")))?;
            let latency_ms = started.elapsed().as_millis() as u64;

            match filter_transcript(&res.text, &[]) {
                Some(text) => Ok(SttResult {
                    text,
                    latency_ms,
                    dropped_as_silence: false,
                    provider_label: "parakeet".to_string(),
                }),
                None => Ok(SttResult {
                    text: String::new(),
                    latency_ms,
                    dropped_as_silence: true,
                    provider_label: "parakeet".to_string(),
                }),
            }
        }

        #[cfg(not(feature = "parakeet"))]
        {
            let _ = (model_dir, req, custom_glossary, cancel);
            Err(VoxError::Config(
                "VoxLink was built without the 'parakeet' feature; rebuild with default features to enable offline Parakeet STT"
                    .to_string(),
            ))
        }
    }
}
