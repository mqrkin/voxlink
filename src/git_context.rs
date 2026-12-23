use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const DEFAULT_PROMPT_MAX_CHARS: usize = 700;

const CMD_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PID_DEPTH: usize = 5;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_CMD_STDOUT_BYTES: usize = 256 * 1024;
const MAX_CHANGED_FILES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GitContext {
    pub repo_root: Option<PathBuf>,
    pub repo_name: Option<String>,
    pub branch: Option<String>,
    pub changed_files: Vec<String>,
    pub symbols: Vec<String>,
    pub prompt: String,
}

pub fn resolve_cwd_for_pid(pid: u32) -> Option<PathBuf> {
    let proc_root = format!("/proc/{pid}");
    if fs::metadata(&proc_root).is_err() {
        return None;
    }

    let mut visited: HashSet<u32> = HashSet::new();
    let mut order: Vec<(usize, u32)> = Vec::new();
    let mut queue: VecDeque<(usize, u32)> = VecDeque::new();

    visited.insert(pid);
    queue.push_back((0, pid));

    while let Some((depth, current)) = queue.pop_front() {
        order.push((depth, current));
        if depth >= MAX_PID_DEPTH {
            continue;
        }
        for child in read_child_pids(current) {
            if visited.insert(child) {
                queue.push_back((depth + 1, child));
            }
        }
    }

    // Check tmux client panes when a descendant (or the process itself) is tmux.
    let has_tmux = order.iter().any(|&(_, p)| is_tmux_process(p));
    if has_tmux && let Some(pane_cwd) = resolve_tmux_client_cwd(&visited) {
        return Some(pane_cwd);
    }

    // Prefer the deepest descendant with a readable /proc/<pid>/cwd, falling back to root pid.
    order.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, p) in order {
        if let Ok(cwd) = fs::read_link(format!("/proc/{p}/cwd")) {
            return Some(cwd);
        }
    }

    None
}

pub fn extract_git_context(cwd: &Path, custom_glossary: &[String], max_chars: usize) -> GitContext {
    let repo_root = run_cmd_bounded("git", &["rev-parse", "--show-toplevel"], Some(cwd))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let Some(root) = repo_root else {
        let prompt = build_prompt(custom_glossary, None, None, &[], &[], max_chars);
        return GitContext {
            prompt,
            ..GitContext::default()
        };
    };

    let repo_name = root
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_string);

    let branch = detect_git_branch(&root);
    let changed_files = detect_changed_files(&root);
    let symbols = collect_repo_symbols(&root);
    let prompt = build_prompt(
        custom_glossary,
        repo_name.as_deref(),
        branch.as_deref(),
        &changed_files,
        &symbols,
        max_chars,
    );

    GitContext {
        repo_root: Some(root),
        repo_name,
        branch,
        changed_files,
        symbols,
        prompt,
    }
}

fn detect_git_branch(repo_root: &Path) -> Option<String> {
    if let Some(branch) = run_cmd_bounded("git", &["branch", "--show-current"], Some(repo_root)) {
        let trimmed = branch.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    run_cmd_bounded("git", &["rev-parse", "--short", "HEAD"], Some(repo_root))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn detect_changed_files(repo_root: &Path) -> Vec<String> {
    let Some(raw) = run_cmd_bounded(
        "git",
        &["status", "--porcelain=v1", "-uall"],
        Some(repo_root),
    ) else {
        return Vec::new();
    };

    let mut files = Vec::new();
    for line in raw.lines() {
        if line.len() < 4 {
            continue;
        }
        let path_part = line[3..].trim();
        if path_part.is_empty() {
            continue;
        }
        let resolved = match path_part.rsplit_once(" -> ") {
            Some((_, new_path)) => new_path.trim(),
            None => path_part,
        };
        let unquoted = resolved.trim_matches('"');
        if !unquoted.is_empty() {
            files.push(unquoted.to_string());
            if files.len() >= MAX_CHANGED_FILES {
                break;
            }
        }
    }
    files
}

fn collect_repo_symbols(repo_root: &Path) -> Vec<String> {
    let mut symbols = Vec::new();

    if let Some(cargo_raw) = read_bounded_string(&repo_root.join("Cargo.toml"), MAX_MANIFEST_BYTES)
        && let Ok(parsed) = toml::from_str::<toml::Value>(&cargo_raw)
    {
        if let Some(pkg_name) = parsed
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
        {
            symbols.push(pkg_name.to_string());
        }

        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(table) = parsed.get(section).and_then(toml::Value::as_table) {
                for key in table.keys() {
                    symbols.push(key.clone());
                }
            }
        }

        if let Some(ws_deps) = parsed
            .get("workspace")
            .and_then(|w| w.get("dependencies"))
            .and_then(toml::Value::as_table)
        {
            for key in ws_deps.keys() {
                symbols.push(key.clone());
            }
        }
    }

    if let Some(pkg_raw) = read_bounded_string(&repo_root.join("package.json"), MAX_MANIFEST_BYTES)
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&pkg_raw)
    {
        if let Some(name) = parsed.get("name").and_then(serde_json::Value::as_str) {
            symbols.push(name.to_string());
        }
        for section in ["dependencies", "devDependencies"] {
            if let Some(obj) = parsed.get(section).and_then(serde_json::Value::as_object) {
                for key in obj.keys() {
                    symbols.push(key.clone());
                }
            }
        }
    }

    if let Ok(entries) = fs::read_dir(repo_root) {
        let mut dirs: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let ft = entry.file_type().ok()?;
                if !ft.is_dir() {
                    return None;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.')
                    || matches!(
                        name.as_str(),
                        "target" | "node_modules" | "dist" | "build" | "__pycache__" | "vendor"
                    )
                {
                    return None;
                }
                Some(name)
            })
            .collect();
        dirs.sort();
        symbols.extend(dirs);
    }

    dedup_case_insensitive(symbols)
}

fn build_prompt(
    custom_glossary: &[String],
    repo_name: Option<&str>,
    branch: Option<&str>,
    changed_files: &[String],
    symbols: &[String],
    max_chars: usize,
) -> String {
    if max_chars == 0 {
        return String::new();
    }

    let mut ordered: Vec<String> = Vec::new();

    // 1. Custom glossary (highest priority)
    for term in custom_glossary {
        ordered.push(term.clone());
    }

    // 2. Repo name + branch
    if let Some(repo) = repo_name {
        ordered.push(repo.to_string());
    }
    if let Some(br) = branch {
        ordered.push(br.to_string());
    }

    // 3. Changed file stems and filenames
    for rel in changed_files {
        let p = Path::new(rel);
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            ordered.push(stem.to_string());
        }
        if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            ordered.push(name.to_string());
        }
    }

    // 4. Manifest identifiers & top-level directories
    for sym in symbols {
        ordered.push(sym.clone());
    }

    let unique = dedup_case_insensitive(ordered);

    let mut out = String::new();
    let mut char_count = 0usize;

    for token in unique {
        let token_chars = token.chars().count();
        if token_chars == 0 {
            continue;
        }

        if out.is_empty() {
            if token_chars <= max_chars {
                out.push_str(&token);
                char_count = token_chars;
            } else {
                let truncated: String = token.chars().take(max_chars).collect();
                let clean = truncated.trim_end_matches([',', ' ', '\t']);
                out.push_str(clean);
                break;
            }
        } else {
            let needed = 2 + token_chars;
            if char_count + needed > max_chars {
                break;
            }
            out.push_str(", ");
            out.push_str(&token);
            char_count += needed;
        }
    }

    out
}

fn dedup_case_insensitive(tokens: Vec<String>) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for raw in tokens {
        let cleaned = sanitize_token(&raw);
        if cleaned.is_empty() {
            continue;
        }
        if seen.insert(cleaned.to_lowercase()) {
            out.push(cleaned);
        }
    }
    out
}

fn sanitize_token(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_matches(|c: char| c == ',' || c.is_whitespace())
        .to_string()
}

fn read_bounded_string(path: &Path, max_bytes: u64) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = String::new();
    file.take(max_bytes).read_to_string(&mut buf).ok()?;
    Some(buf)
}

fn read_child_pids(pid: u32) -> Vec<u32> {
    let task_dir = format!("/proc/{pid}/task");
    let Ok(entries) = fs::read_dir(task_dir) else {
        return Vec::new();
    };
    let mut children = Vec::new();
    for entry in entries.flatten() {
        let children_path = entry.path().join("children");
        if let Ok(content) = fs::read_to_string(children_path) {
            for tok in content.split_whitespace() {
                if let Ok(cpid) = tok.parse::<u32>() {
                    children.push(cpid);
                }
            }
        }
    }
    children
}

fn is_tmux_process(pid: u32) -> bool {
    if let Ok(comm) = fs::read_to_string(format!("/proc/{pid}/comm")) {
        let trimmed = comm.trim();
        if trimmed == "tmux" || trimmed.starts_with("tmux:") {
            return true;
        }
    }
    false
}

fn resolve_tmux_client_cwd(visited_pids: &HashSet<u32>) -> Option<PathBuf> {
    let raw = run_cmd_bounded(
        "tmux",
        &["list-clients", "-F", "#{client_pid}\t#{pane_current_path}"],
        None,
    )?;

    for line in raw.lines() {
        let Some((pid_str, pane_path)) = line.split_once('\t') else {
            continue;
        };
        if let Ok(client_pid) = pid_str.trim().parse::<u32>()
            && visited_pids.contains(&client_pid)
        {
            let path = PathBuf::from(pane_path.trim());
            if path.is_dir() {
                return Some(path);
            }
        }
    }

    None
}

fn run_cmd_bounded(program: &str, args: &[&str], cwd: Option<&Path>) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;

    // Drain stdout on a short-lived reader thread so large output never deadlocks wait().
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .by_ref()
            .take(MAX_CMD_STDOUT_BYTES as u64)
            .read_to_end(&mut buf);
        buf
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= CMD_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let bytes = reader.join().ok()?;
    let status = status?;
    if !status.success() {
        return None;
    }

    Some(String::from_utf8_lossy(&bytes).into_owned())
}
