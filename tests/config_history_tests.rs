use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use clap::Parser;
use voxlink::cli::{Cli, Command, GuiArgs, MicCmd, ModelCmd};
use voxlink::config::{Config, PasteMode, SttProvider, ThemeMode, UiLang};
use voxlink::error::VoxError;
use voxlink::history::{HistoryStore, NewEntry};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(prefix: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("voxlink-{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sample_entry(text: &str, repo: Option<&str>) -> NewEntry {
    NewEntry {
        text: text.to_string(),
        language: "ru".to_string(),
        provider: "groq".to_string(),
        model: "whisper-large-v3-turbo".to_string(),
        duration_ms: 1450,
        latency_ms: 380,
        git_repo: repo.map(str::to_string),
        git_branch: Some("main".to_string()),
        created_at: None,
    }
}

#[test]
fn config_save_sets_0700_parent_and_0600_file_atomically() {
    let tmp = TempTestDir::new("cfg-perms");
    let nested_dir = tmp.path.join("nested").join("voxlink");
    let cfg_path = nested_dir.join("config.toml");

    let cfg = Config {
        provider: SttProvider::Groq,
        api_key: "vox_test_secret_token_987654321".to_string(),
        endpoint_url: None,
        model: "whisper-large-v3-turbo".to_string(),
        language: "ru".to_string(),
        custom_glossary: vec!["PipeWire".into(), "Niri".into()],
        paste_mode: PasteMode::Terminal,
        auto_enter: true,
        theme: ThemeMode::Dark,
        max_record_secs: 180,
        virtual_mic_name: "voxlink_mic".to_string(),
        history_max_entries: 250,
        ..Config::default()
    };

    cfg.save(&cfg_path).expect("save config");

    let dir_mode = fs::metadata(&nested_dir).unwrap().permissions().mode() & 0o777;
    let file_mode = fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "parent config dir must be 0o700");
    assert_eq!(file_mode, 0o600, "config file must be 0o600");

    // No leftover temporary atomic rename files in parent directory.
    let entries: Vec<_> = fs::read_dir(&nested_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["config.toml".to_string()]);

    let loaded = Config::load(&cfg_path).expect("reload config");
    assert_eq!(loaded, cfg);
}

#[test]
fn config_parakeet_provider_roundtrip_and_effective_model_dir() {
    let tmp = TempTestDir::new("cfg-parakeet");
    let cfg_path = tmp.path.join("config.toml");

    let cfg = Config {
        provider: SttProvider::Parakeet,
        parakeet_model_dir: Some("/tmp/custom-parakeet".to_string()),
        model: SttProvider::Parakeet.default_model().to_string(),
        ..Config::default()
    };

    cfg.save(&cfg_path).expect("save parakeet config");
    let raw = fs::read_to_string(&cfg_path).expect("read saved config");
    assert!(raw.contains("provider = \"parakeet\""));
    assert!(raw.contains("parakeet_model_dir = \"/tmp/custom-parakeet\""));

    let loaded = Config::load(&cfg_path).expect("reload parakeet config");
    assert_eq!(loaded.provider, SttProvider::Parakeet);
    assert_eq!(loaded.provider.as_str(), "parakeet");
    assert_eq!(loaded.provider.default_endpoint(), "");
    assert_eq!(loaded.provider.default_model(), "parakeet-tdt-0.6b-v3-int8");
    assert_eq!(loaded.provider.env_var_name(), None);
    assert_eq!(
        loaded.effective_parakeet_model_dir(),
        PathBuf::from("/tmp/custom-parakeet")
    );

    let trimmed_cfg = Config {
        provider: SttProvider::Parakeet,
        parakeet_model_dir: Some("  /tmp/trimmed-parakeet  ".to_string()),
        ..Config::default()
    };
    assert_eq!(
        trimmed_cfg.effective_parakeet_model_dir(),
        PathBuf::from("/tmp/trimmed-parakeet")
    );

    let default_dir = voxlink::parakeet::default_model_dir();
    let ws_cfg = Config {
        provider: SttProvider::Parakeet,
        parakeet_model_dir: Some("   ".to_string()),
        ..Config::default()
    };
    assert_eq!(ws_cfg.effective_parakeet_model_dir(), default_dir);

    let none_cfg = Config {
        provider: SttProvider::Parakeet,
        parakeet_model_dir: None,
        ..Config::default()
    };
    assert_eq!(none_cfg.effective_parakeet_model_dir(), default_dir);
}

#[test]
fn config_debug_redacts_api_key() {
    let secret = "vox_test_never_print_this_secret_12345";
    let cfg = Config {
        api_key: secret.to_string(),
        ..Config::default()
    };

    let dbg = format!("{cfg:?}");
    assert!(
        !dbg.contains(secret),
        "Debug output leaked raw api_key: {dbg}"
    );
    assert!(
        dbg.contains("[REDACTED]"),
        "Debug output must include [REDACTED]: {dbg}"
    );
}

#[test]
fn config_resolve_api_key_precedence() {
    let groq_cfg = Config {
        provider: SttProvider::Groq,
        api_key: "file_key".to_string(),
        ..Config::default()
    };

    // 1. VOXLINK_API_KEY overrides provider env and config file
    let env_all = HashMap::from([
        ("VOXLINK_API_KEY", "vox_env_key"),
        ("GROQ_API_KEY", "groq_env_key"),
    ]);
    assert_eq!(
        groq_cfg.resolve_api_key_with_env(|k| env_all.get(k).map(|v| (*v).to_string())),
        Some("vox_env_key".to_string())
    );

    // 2. Provider env overrides config file
    let env_provider = HashMap::from([("GROQ_API_KEY", "groq_env_key")]);
    assert_eq!(
        groq_cfg.resolve_api_key_with_env(|k| env_provider.get(k).map(|v| (*v).to_string())),
        Some("groq_env_key".to_string())
    );

    // 3. Config file used when env vars absent
    assert_eq!(
        groq_cfg.resolve_api_key_with_env(|_| None),
        Some("file_key".to_string())
    );

    // 4. OpenAI provider honors OPENAI_API_KEY, not GROQ_API_KEY
    let openai_cfg = Config {
        provider: SttProvider::OpenAi,
        api_key: String::new(),
        ..Config::default()
    };
    let env_openai = HashMap::from([
        ("GROQ_API_KEY", "wrong_provider_key"),
        ("OPENAI_API_KEY", "sk_openai_key"),
    ]);
    assert_eq!(
        openai_cfg.resolve_api_key_with_env(|k| env_openai.get(k).map(|v| (*v).to_string())),
        Some("sk_openai_key".to_string())
    );

    // 5. Empty everywhere -> None
    assert_eq!(openai_cfg.resolve_api_key_with_env(|_| None), None);
}

#[test]
fn config_load_invalid_toml_returns_config_error() {
    let tmp = TempTestDir::new("cfg-bad-toml");
    let cfg_path = tmp.path.join("config.toml");
    fs::write(&cfg_path, "provider = [broken toml").unwrap();

    let err = Config::load(&cfg_path).expect_err("malformed TOML must error");
    assert!(
        matches!(err, VoxError::Config(_)),
        "expected VoxError::Config, got: {err:?}"
    );
}

#[test]
fn config_load_missing_file_returns_defaults() {
    let tmp = TempTestDir::new("cfg-missing");
    let cfg_path = tmp.path.join("does-not-exist.toml");

    let cfg = Config::load(&cfg_path).expect("missing file falls back to defaults");
    assert_eq!(cfg, Config::default());
    assert_eq!(cfg.language, "en");
    assert_eq!(cfg.ui_language, UiLang::En);
    assert_eq!(UiLang::ALL[0], UiLang::En);
    assert_eq!(UiLang::ALL[3], UiLang::Ru);
    assert_eq!(cfg.virtual_mic_name, "voxlink_mic");
    assert_eq!(cfg.max_record_secs, 300);
}

#[test]
fn history_store_insert_search_prune_delete_and_clear() {
    let tmp = TempTestDir::new("history");
    let db_path = tmp.path.join("data").join("history.db");

    let store = HistoryStore::open_with_max_entries(&db_path, 3).expect("open history db");

    let id1 = store
        .insert(&sample_entry("Первая запись про PipeWire", Some("voxlink")))
        .expect("insert 1");
    let id2 = store
        .insert(&sample_entry("Fix cargo clippy warnings", Some("voxlink")))
        .expect("insert 2");
    let id3 = store
        .insert(&sample_entry(
            "Настрой виртуальный микрофон",
            Some("dotfiles"),
        ))
        .expect("insert 3");
    let id4 = store
        .insert(&sample_entry(
            "Четвёртая запись для pruning",
            Some("voxlink"),
        ))
        .expect("insert 4");

    assert!(id1 < id2 && id2 < id3 && id3 < id4);

    // Max entries = 3 -> oldest entry (id1) must be pruned automatically.
    let all = store.list(None, 20).expect("list all");
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].id, id4);
    assert_eq!(all[1].id, id3);
    assert_eq!(all[2].id, id2);
    assert!(all.iter().all(|e| e.id != id1));

    // Cyrillic case-insensitive substring search
    let cyr = store
        .list(Some("ВИРТУАЛЬНЫЙ"), 10)
        .expect("search cyrillic");
    assert_eq!(cyr.len(), 1);
    assert_eq!(cyr[0].id, id3);

    // Latin case-insensitive substring search
    let lat = store.list(Some("CLIPPY"), 10).expect("search latin");
    assert_eq!(lat.len(), 1);
    assert_eq!(lat[0].id, id2);

    // Delete existing and non-existing id
    assert!(store.delete(id3).expect("delete existing"));
    assert!(!store.delete(id3).expect("delete missing"));
    assert_eq!(store.list(None, 10).unwrap().len(), 2);

    // Clear removes remaining rows
    let cleared = store.clear().expect("clear");
    assert_eq!(cleared, 2);
    assert!(store.list(None, 10).unwrap().is_empty());
}

#[test]
fn cli_parses_valid_commands_and_rejects_unknown() {
    let toggle = Cli::try_parse_from(["voxlink", "toggle"]).expect("parse toggle");
    assert_eq!(toggle.command, Command::Toggle);

    let cancel = Cli::try_parse_from(["voxlink", "cancel"]).expect("parse cancel");
    assert_eq!(cancel.command, Command::Cancel);

    let pair = Cli::try_parse_from(["voxlink", "mic", "pair", "192.0.2.42:37123", "123456"])
        .expect("parse mic pair");
    assert_eq!(
        pair.command,
        Command::Mic {
            cmd: MicCmd::Pair {
                endpoint: "192.0.2.42:37123".to_string(),
                code: "123456".to_string(),
            }
        }
    );

    let hud = Cli::try_parse_from(["voxlink", "gui", "--hud"]).expect("parse gui --hud");
    assert_eq!(
        hud.command,
        Command::Gui(GuiArgs {
            hud: true,
            screenshot: None,
            theme: None,
        })
    );

    let shot = Cli::try_parse_from(["voxlink", "gui", "--screenshot", "/tmp/out"])
        .expect("parse gui --screenshot");
    assert_eq!(
        shot.command,
        Command::Gui(GuiArgs {
            hud: false,
            screenshot: Some(PathBuf::from("/tmp/out")),
            theme: None,
        })
    );

    let model_status =
        Cli::try_parse_from(["voxlink", "model", "status"]).expect("parse model status");
    assert_eq!(
        model_status.command,
        Command::Model {
            cmd: ModelCmd::Status,
        }
    );

    let model_download =
        Cli::try_parse_from(["voxlink", "model", "download"]).expect("parse model download");
    assert_eq!(
        model_download.command,
        Command::Model {
            cmd: ModelCmd::Download,
        }
    );

    let model_delete =
        Cli::try_parse_from(["voxlink", "model", "delete"]).expect("parse model delete");
    assert_eq!(
        model_delete.command,
        Command::Model {
            cmd: ModelCmd::Delete,
        }
    );

    let bad_model = Cli::try_parse_from(["voxlink", "model", "invalid-action"]);
    assert!(
        bad_model.is_err(),
        "unknown model subcommand must be rejected"
    );

    let bad = Cli::try_parse_from(["voxlink", "nonexistent-cmd"]);
    assert!(bad.is_err(), "unknown subcommand must be rejected");
}

#[test]
fn config_load_ignores_unknown_future_keys_and_handles_boundary_values() {
    let tmp = TempTestDir::new("cfg-forward-compat");
    let cfg_path = tmp.path.join("config.toml");

    fs::write(
        &cfg_path,
        r#"
future_flag = true
experimental_v2 = "abc"
language = "de"
max_record_secs = 0
hold_threshold_ms = 0
history_max_entries = 0
"#,
    )
    .expect("write forward-compat config");

    let cfg = Config::load(&cfg_path).expect("unknown future keys and zero bounds must load");
    assert_eq!(cfg.language, "de");
    assert_eq!(cfg.max_record_secs, 0);
    assert_eq!(cfg.hold_threshold_ms, 0);
    assert_eq!(cfg.history_max_entries, 0);
    // Omitted keys preserve defaults.
    let defaults = Config::default();
    assert_eq!(cfg.provider, defaults.provider);
    assert_eq!(cfg.ui_language, defaults.ui_language);
    assert_eq!(cfg.virtual_mic_name, defaults.virtual_mic_name);
    assert_eq!(cfg.hotkey_mode, defaults.hotkey_mode);
    assert_eq!(cfg.hotkey_key, defaults.hotkey_key);
    assert_eq!(cfg.hotkey_tap_passthrough, defaults.hotkey_tap_passthrough);

    // Invalid enum values must return VoxError::Config.
    let bad_lang_path = tmp.path.join("bad_lang.toml");
    fs::write(&bad_lang_path, "ui_language = \"klingon\"\n").expect("write bad ui_language");
    let err_lang = Config::load(&bad_lang_path).expect_err("invalid ui_language must error");
    assert!(
        matches!(err_lang, VoxError::Config(_)),
        "expected VoxError::Config for invalid ui_language, got {err_lang:?}"
    );

    let bad_mode_path = tmp.path.join("bad_mode.toml");
    fs::write(&bad_mode_path, "hotkey_mode = \"teleport\"\n").expect("write bad hotkey_mode");
    let err_mode = Config::load(&bad_mode_path).expect_err("invalid hotkey_mode must error");
    assert!(
        matches!(err_mode, VoxError::Config(_)),
        "expected VoxError::Config for invalid hotkey_mode, got {err_mode:?}"
    );
}

#[test]
fn history_store_rejects_corrupt_sqlite_file_cleanly() {
    let tmp = TempTestDir::new("history-corrupt");
    let db_path = tmp.path.join("history.db");
    fs::write(&db_path, b"not a valid sqlite3 header").expect("write corrupt sqlite file");

    match HistoryStore::open(&db_path) {
        Err(VoxError::Sqlite(_)) => {}
        Ok(_) => panic!("corrupt sqlite file must fail to open"),
        Err(other) => panic!("expected VoxError::Sqlite, got {other:?}"),
    }
}

#[test]
fn history_store_zero_max_entries_disables_pruning_and_unicode_search_matches_cjk_and_accents() {
    let tmp = TempTestDir::new("history-unicode");
    let db_path = tmp.path.join("history.db");

    let store = HistoryStore::open_with_max_entries(&db_path, 0).expect("open unbounded history");
    let id_es = store
        .insert(&sample_entry("configuración de audio", Some("voxlink")))
        .expect("insert es");
    let id_de = store
        .insert(&sample_entry(
            "Übersicht der Einstellungen",
            Some("voxlink"),
        ))
        .expect("insert de");
    let id_fr = store
        .insert(&sample_entry("paramètres du micro", Some("voxlink")))
        .expect("insert fr");
    let id_zh = store
        .insert(&sample_entry("语音识别引擎测试", Some("voxlink")))
        .expect("insert zh");

    assert_eq!(
        store.count().expect("count"),
        4,
        "max_entries = 0 must disable pruning"
    );

    let de_hits = store
        .list(Some("übersicht"), 10)
        .expect("search german umlaut");
    assert_eq!(de_hits.len(), 1);
    assert_eq!(de_hits[0].id, id_de);

    let zh_hits = store.list(Some("语音识别"), 10).expect("search cjk");
    assert_eq!(zh_hits.len(), 1);
    assert_eq!(zh_hits[0].id, id_zh);

    let es_hits = store
        .list(Some("CONFIGURACIÓN"), 10)
        .expect("search spanish accent");
    assert_eq!(es_hits.len(), 1);
    assert_eq!(es_hits[0].id, id_es);

    let fr_hits = store
        .list(Some("PARAMÈTRES"), 10)
        .expect("search french accent");
    assert_eq!(fr_hits.len(), 1);
    assert_eq!(fr_hits[0].id, id_fr);
}

#[test]
fn provider_profiles_preserve_credentials_across_switches_and_redact_debug() {
    let tmp = TempTestDir::new("provider-profiles");
    let path = tmp.path.join("config.toml");

    let mut cfg = Config {
        provider: SttProvider::Groq,
        api_key: "gsk_super_secret_groq_key".to_string(),
        endpoint_url: Some("https://groq.custom.local/v1".to_string()),
        model: "whisper-large-v3".to_string(),
        preferred_device: Some("192.168.1.14:35253".to_string()),
        ..Config::default()
    };

    // Switch Groq -> OpenAI: Groq profile is preserved, OpenAI starts clean (no key leak).
    cfg.switch_provider(SttProvider::OpenAi);
    assert_eq!(cfg.provider, SttProvider::OpenAi);
    assert!(cfg.api_key.is_empty());
    assert_eq!(cfg.endpoint_url, None);
    assert_eq!(cfg.model, SttProvider::OpenAi.default_model());
    cfg.api_key = "sk_super_secret_openai_key".to_string();
    cfg.model = "gpt-4o-transcribe".to_string();

    // Switch OpenAI -> Parakeet -> Groq: Groq credentials and custom endpoint return intact.
    cfg.switch_provider(SttProvider::Parakeet);
    assert_eq!(cfg.provider, SttProvider::Parakeet);
    assert_eq!(cfg.model, SttProvider::Parakeet.default_model());

    cfg.switch_provider(SttProvider::Groq);
    assert_eq!(cfg.provider, SttProvider::Groq);
    assert_eq!(cfg.api_key, "gsk_super_secret_groq_key");
    assert_eq!(
        cfg.endpoint_url.as_deref(),
        Some("https://groq.custom.local/v1")
    );
    assert_eq!(cfg.model, "whisper-large-v3");

    // Debug output must never leak any API key (top-level or nested inside provider_profiles).
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains("gsk_super_secret_groq_key"), "leaked groq key: {dbg}");
    assert!(!dbg.contains("sk_super_secret_openai_key"), "leaked openai key: {dbg}");

    // Save -> reload (simulated restart/reboot) -> switch back to OpenAI must restore OpenAI key.
    cfg.save(&path).expect("save config with profiles");
    let mut reloaded = Config::load(&path).expect("reload config");
    assert_eq!(reloaded.preferred_device.as_deref(), Some("192.168.1.14:35253"));
    reloaded.switch_provider(SttProvider::OpenAi);
    assert_eq!(reloaded.api_key, "sk_super_secret_openai_key");
    assert_eq!(reloaded.model, "gpt-4o-transcribe");
}
