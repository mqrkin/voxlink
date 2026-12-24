use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::VoxError;

static SAVE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SttProvider {
    #[default]
    Groq,
    OpenAi,
    Local,
    Parakeet,
}

impl SttProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Groq => "groq",
            Self::OpenAi => "openai",
            Self::Local => "local",
            Self::Parakeet => "parakeet",
        }
    }

    pub fn default_endpoint(self) -> &'static str {
        match self {
            Self::Groq => "https://api.groq.com/openai/v1/audio/transcriptions",
            Self::OpenAi => "https://api.openai.com/v1/audio/transcriptions",
            Self::Local => "http://127.0.0.1:8178/inference",
            Self::Parakeet => "",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Groq => "whisper-large-v3-turbo",
            Self::OpenAi => "gpt-4o-mini-transcribe",
            Self::Local => "whisper-1",
            Self::Parakeet => "parakeet-tdt-0.6b-v3-int8",
        }
    }

    pub fn env_var_name(self) -> Option<&'static str> {
        match self {
            Self::Groq => Some("GROQ_API_KEY"),
            Self::OpenAi => Some("OPENAI_API_KEY"),
            Self::Local | Self::Parakeet => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PasteMode {
    #[default]
    Auto,
    Terminal,
    Gui,
    ClipboardOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UiLang {
    #[default]
    En,
    Ru,
    Es,
    De,
    Fr,
    Zh,
}

impl UiLang {
    pub const ALL: [Self; 6] = [Self::En, Self::Es, Self::De, Self::Ru, Self::Fr, Self::Zh];

    pub fn code(self) -> &'static str {
        match self {
            Self::Ru => "ru",
            Self::En => "en",
            Self::Es => "es",
            Self::De => "de",
            Self::Fr => "fr",
            Self::Zh => "zh",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ru => "RU · Русский",
            Self::En => "EN · English",
            Self::Es => "ES · Español",
            Self::De => "DE · Deutsch",
            Self::Fr => "FR · Français",
            Self::Zh => "ZH · 中文",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyMode {
    #[default]
    Hold,
    Toggle,
    Disabled,
}

impl HotkeyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Toggle => "toggle",
            Self::Disabled => "disabled",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderProfile {
    pub api_key: String,
    pub endpoint_url: Option<String>,
    pub model: String,
}

impl fmt::Debug for ProviderProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderProfile")
            .field("api_key", &"[REDACTED]")
            .field("endpoint_url", &self.endpoint_url)
            .field("model", &self.model)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub provider: SttProvider,
    pub api_key: String,
    pub endpoint_url: Option<String>,
    pub parakeet_model_dir: Option<String>,
    pub model: String,
    pub language: String,
    pub custom_glossary: Vec<String>,
    pub paste_mode: PasteMode,
    pub auto_enter: bool,
    pub theme: ThemeMode,
    pub ui_language: UiLang,
    pub max_record_secs: u64,
    pub virtual_mic_name: String,
    pub history_max_entries: usize,
    pub hotkey_mode: HotkeyMode,
    pub hotkey_key: String,
    pub hold_threshold_ms: u64,
    pub hotkey_tap_passthrough: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_profiles: BTreeMap<String, ProviderProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_device: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            provider: SttProvider::Groq,
            api_key: String::new(),
            endpoint_url: None,
            parakeet_model_dir: None,
            model: SttProvider::Groq.default_model().to_string(),
            language: "en".to_string(),
            custom_glossary: Vec::new(),
            paste_mode: PasteMode::Auto,
            auto_enter: false,
            theme: ThemeMode::Dark,
            ui_language: UiLang::En,
            max_record_secs: 300,
            virtual_mic_name: "voxlink_mic".to_string(),
            history_max_entries: 500,
            hotkey_mode: HotkeyMode::Hold,
            hotkey_key: "grave".to_string(),
            hold_threshold_ms: 220,
            hotkey_tap_passthrough: true,
            provider_profiles: BTreeMap::new(),
            preferred_device: None,
        }
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("provider", &self.provider)
            .field("api_key", &"[REDACTED]")
            .field("endpoint_url", &self.endpoint_url)
            .field("parakeet_model_dir", &self.parakeet_model_dir)
            .field("model", &self.model)
            .field("language", &self.language)
            .field("custom_glossary", &self.custom_glossary)
            .field("paste_mode", &self.paste_mode)
            .field("auto_enter", &self.auto_enter)
            .field("theme", &self.theme)
            .field("ui_language", &self.ui_language)
            .field("max_record_secs", &self.max_record_secs)
            .field("virtual_mic_name", &self.virtual_mic_name)
            .field("history_max_entries", &self.history_max_entries)
            .field("hotkey_mode", &self.hotkey_mode)
            .field("hotkey_key", &self.hotkey_key)
            .field("hold_threshold_ms", &self.hold_threshold_ms)
            .field("hotkey_tap_passthrough", &self.hotkey_tap_passthrough)
            .field("provider_profiles", &self.provider_profiles)
            .field("preferred_device", &self.preferred_device)
            .finish()
    }
}

impl Config {
    pub fn default_path() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join("voxlink").join("config.toml");
        }
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("voxlink")
            .join("config.toml")
    }

    pub fn load(path: &Path) -> Result<Self, VoxError> {
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(VoxError::Io(err)),
        };

        toml::from_str::<Self>(&raw).map_err(|err| VoxError::Config(err.to_string()))
    }

    pub fn save(&self, path: &Path) -> Result<(), VoxError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;

        let serialized =
            toml::to_string_pretty(self).map_err(|err| VoxError::Config(err.to_string()))?;

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let seq = SAVE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

        let write_result = (|| -> Result<(), VoxError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }

        write_result
    }

    /// Switches active STT provider while preserving per-provider API key, endpoint,
    /// and model inside `provider_profiles` so toggling providers never wipes credentials.
    pub fn switch_provider(&mut self, next: SttProvider) {
        if self.provider == next {
            return;
        }
        if self.provider != SttProvider::Parakeet {
            self.provider_profiles.insert(
                self.provider.as_str().to_string(),
                ProviderProfile {
                    api_key: self.api_key.clone(),
                    endpoint_url: self.endpoint_url.clone(),
                    model: self.model.clone(),
                },
            );
        }
        self.provider = next;
        if next == SttProvider::Parakeet {
            self.model = next.default_model().to_string();
            return;
        }
        if let Some(saved) = self.provider_profiles.get(next.as_str()).cloned() {
            self.api_key = saved.api_key;
            self.endpoint_url = saved.endpoint_url;
            self.model = if saved.model.trim().is_empty() {
                next.default_model().to_string()
            } else {
                saved.model
            };
        } else {
            self.api_key.clear();
            self.endpoint_url = None;
            self.model = next.default_model().to_string();
        }
    }

    /// Mirrors edits to the active non-Parakeet provider into `provider_profiles`
    /// once per-provider profiles are in use so saved state never diverges.
    pub fn snapshot_active_provider_profile(&mut self) {
        if self.provider != SttProvider::Parakeet && !self.provider_profiles.is_empty() {
            self.provider_profiles.insert(
                self.provider.as_str().to_string(),
                ProviderProfile {
                    api_key: self.api_key.clone(),
                    endpoint_url: self.endpoint_url.clone(),
                    model: self.model.clone(),
                },
            );
        }
    }

    pub fn effective_endpoint(&self) -> &str {
        self.endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.provider.default_endpoint())
    }

    pub fn effective_parakeet_model_dir(&self) -> PathBuf {
        self.parakeet_model_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(crate::parakeet::default_model_dir)
    }

    pub fn resolve_api_key(&self) -> Option<String> {
        self.resolve_api_key_with_env(|name| std::env::var(name).ok())
    }

    pub fn resolve_api_key_with_env<F>(&self, env_get: F) -> Option<String>
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(val) = env_get("VOXLINK_API_KEY").and_then(non_empty_trimmed) {
            return Some(val);
        }
        if let Some(provider_var) = self.provider.env_var_name()
            && let Some(val) = env_get(provider_var).and_then(non_empty_trimmed)
        {
            return Some(val);
        }
        non_empty_trimmed(self.api_key.clone())
    }
}

fn non_empty_trimmed(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}
