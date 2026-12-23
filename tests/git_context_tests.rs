use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

use voxlink::git_context::{extract_git_context, resolve_cwd_for_pid};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
// Prevent parallel git subprocess tests in this binary from briefly appearing as
// children of std::process::id() while resolve_cwd_for_pid(std::process::id()) runs.
static SELF_PID_GUARD: RwLock<()> = RwLock::new(());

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

fn run_git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "VoxLink Test")
        .env("GIT_AUTHOR_EMAIL", "test@voxlink.local")
        .env("GIT_COMMITTER_NAME", "VoxLink Test")
        .env("GIT_COMMITTER_EMAIL", "test@voxlink.local")
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed in {}", dir.display());
}

#[test]
fn extract_git_context_reads_repo_branch_changed_files_manifest_and_glossary() {
    let _read_guard = SELF_PID_GUARD.read().unwrap();
    let tmp = TempTestDir::new("git-ctx-repo");
    let repo_dir = tmp.path.join("voxlink-sample");
    fs::create_dir_all(repo_dir.join("src/gui")).unwrap();

    run_git(&repo_dir, &["init", "-b", "feat/voice-hud"]);

    fs::write(
        repo_dir.join("Cargo.toml"),
        r#"[package]
name = "voxlink"
version = "0.1.0"

[dependencies]
eframe = "0.38.1"
rusqlite = "0.44.0"
"#,
    )
    .unwrap();
    fs::write(repo_dir.join("src/git_context.rs"), "// ctx\n").unwrap();
    fs::write(repo_dir.join("src/gui/theme.rs"), "// theme\n").unwrap();

    let glossary = vec![
        "agy".to_string(),
        "PipeWire".to_string(),
        "AGY".to_string(), // duplicate differing only by case
    ];

    let ctx = extract_git_context(&repo_dir.join("src"), &glossary, 700);

    assert_eq!(
        ctx.repo_root.as_deref(),
        Some(fs::canonicalize(&repo_dir).unwrap().as_path())
    );
    assert_eq!(ctx.repo_name.as_deref(), Some("voxlink-sample"));
    assert_eq!(ctx.branch.as_deref(), Some("feat/voice-hud"));
    assert!(
        ctx.changed_files
            .iter()
            .any(|f| f.ends_with("src/git_context.rs")),
        "expected src/git_context.rs in changed_files: {:?}",
        ctx.changed_files
    );
    assert!(
        ctx.changed_files
            .iter()
            .any(|f| f.ends_with("src/gui/theme.rs")),
        "expected src/gui/theme.rs in changed_files: {:?}",
        ctx.changed_files
    );

    assert!(ctx.prompt.chars().count() <= 700);
    assert!(ctx.prompt.contains("agy"), "prompt: {}", ctx.prompt);
    assert!(ctx.prompt.contains("PipeWire"), "prompt: {}", ctx.prompt);
    assert!(ctx.prompt.contains("git_context"), "prompt: {}", ctx.prompt);
    assert!(ctx.prompt.contains("theme"), "prompt: {}", ctx.prompt);
    assert!(ctx.prompt.contains("eframe"), "prompt: {}", ctx.prompt);
    assert!(ctx.prompt.contains("rusqlite"), "prompt: {}", ctx.prompt);

    // Case-insensitive deduplication: "agy" must appear only once as a token.
    let agy_count = ctx
        .prompt
        .split(", ")
        .filter(|tok| tok.eq_ignore_ascii_case("agy"))
        .count();
    assert_eq!(
        agy_count, 1,
        "expected deduplicated 'agy' in {}",
        ctx.prompt
    );
}

#[test]
fn extract_git_context_in_non_git_dir_returns_none_root_and_keeps_glossary() {
    let _read_guard = SELF_PID_GUARD.read().unwrap();
    let tmp = TempTestDir::new("git-ctx-nongit");
    let glossary = vec!["PipeWire".to_string(), "Wayland".to_string()];

    let ctx = extract_git_context(&tmp.path, &glossary, 700);

    assert!(ctx.repo_root.is_none());
    assert!(ctx.repo_name.is_none());
    assert!(ctx.branch.is_none());
    assert!(ctx.changed_files.is_empty());
    assert_eq!(ctx.prompt, "PipeWire, Wayland");
}

#[test]
fn extract_git_context_truncates_utf8_within_budget_without_dangling_comma() {
    let _read_guard = SELF_PID_GUARD.read().unwrap();
    let tmp = TempTestDir::new("git-ctx-budget");

    let mut glossary = Vec::with_capacity(200);
    for i in 0..200 {
        if i % 2 == 0 {
            glossary.push(format!("КириллическийТокенНомер{i:03}_Модуль"));
        } else {
            glossary.push(format!("LatinIdentifierTokenNumber{i:03}_Module"));
        }
    }

    let ctx = extract_git_context(&tmp.path, &glossary, 120);
    let char_len = ctx.prompt.chars().count();
    assert!(
        char_len > 0 && char_len <= 120,
        "expected 1..=120 chars, got {char_len}: '{}'",
        ctx.prompt
    );
    assert!(
        !ctx.prompt.ends_with(',') && !ctx.prompt.ends_with(", "),
        "prompt must not end with dangling comma: '{}'",
        ctx.prompt
    );

    // Single token longer than budget must also truncate cleanly on UTF-8 char boundary.
    let huge =
        vec!["ОченьДлинныйКириллическийИдентификаторДляПроверкиОбрезкиБезРазрываUTF8".to_string()];
    let tiny = extract_git_context(&tmp.path, &huge, 15);
    assert!(tiny.prompt.chars().count() <= 15);
    assert!(!tiny.prompt.is_empty());
    assert!(!tiny.prompt.ends_with(','));
}

#[test]
fn resolve_cwd_for_pid_handles_self_and_nonexistent_pid() {
    let _write_guard = SELF_PID_GUARD.write().unwrap();
    let expected = std::env::current_dir().expect("current_dir");
    let resolved = resolve_cwd_for_pid(std::process::id()).expect("self pid cwd");
    assert_eq!(resolved, expected);

    assert!(
        resolve_cwd_for_pid(u32::MAX).is_none(),
        "nonexistent PID must return None"
    );
}
