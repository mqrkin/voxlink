use std::io::{ErrorKind, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::PasteMode;
use crate::error::VoxError;

const COMPOSITOR_TIMEOUT: Duration = Duration::from_millis(1500);
const PASTE_CMD_TIMEOUT: Duration = Duration::from_secs(3);
const CLIPBOARD_SETTLE_DELAY: Duration = Duration::from_millis(30);
const ENTER_SETTLE_DELAY: Duration = Duration::from_millis(60);
const MAX_COMPOSITOR_STDOUT_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CompositorKind {
    Niri,
    Hyprland,
    Sway,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FocusedWindow {
    pub app_id: String,
    pub title: String,
    pub pid: Option<u32>,
    pub compositor: CompositorKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteShortcut {
    CtrlShiftV,
    CtrlV,
    ClipboardOnly,
}

pub fn parse_niri_focused(json: &str) -> Option<FocusedWindow> {
    let val: Value = serde_json::from_str(json).ok()?;
    let obj = val.as_object()?;
    if obj.is_empty() {
        return None;
    }

    let app_id = obj
        .get("app_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let pid = json_positive_u32(obj.get("pid"));

    if app_id.is_empty() && title.is_empty() && pid.is_none() && !obj.contains_key("id") {
        return None;
    }

    Some(FocusedWindow {
        app_id,
        title,
        pid,
        compositor: CompositorKind::Niri,
    })
}

pub fn parse_hyprland_focused(json: &str) -> Option<FocusedWindow> {
    let val: Value = serde_json::from_str(json).ok()?;
    let obj = val.as_object()?;
    if obj.is_empty() {
        return None;
    }

    let app_id = obj
        .get("class")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| obj.get("initialClass").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let pid = json_positive_u32(obj.get("pid"));

    if app_id.is_empty() && title.is_empty() && pid.is_none() {
        return None;
    }

    Some(FocusedWindow {
        app_id,
        title,
        pid,
        compositor: CompositorKind::Hyprland,
    })
}

pub fn parse_sway_focused(json: &str) -> Option<FocusedWindow> {
    let val: Value = serde_json::from_str(json).ok()?;
    find_sway_focused_node(&val)
}

fn find_sway_focused_node(node: &Value) -> Option<FocusedWindow> {
    let obj = node.as_object()?;

    // Recurse into children first so leaf windows win over parent containers.
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = obj.get(key).and_then(Value::as_array) {
            for child in children {
                if let Some(found) = find_sway_focused_node(child) {
                    return Some(found);
                }
            }
        }
    }

    if obj.get("focused").and_then(Value::as_bool) != Some(true) {
        return None;
    }

    let app_id = obj
        .get("app_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            node.pointer("/window_properties/class")
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .to_string();
    let title = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let pid = json_positive_u32(obj.get("pid"));

    Some(FocusedWindow {
        app_id,
        title,
        pid,
        compositor: CompositorKind::Sway,
    })
}

pub fn detect_focused_window() -> FocusedWindow {
    if env_non_empty("NIRI_SOCKET")
        && let Some(raw) =
            run_stdout_bounded("niri", &["msg", "-j", "focused-window"], COMPOSITOR_TIMEOUT)
        && let Some(win) = parse_niri_focused(&raw)
    {
        return win;
    }

    if env_non_empty("HYPRLAND_INSTANCE_SIGNATURE")
        && let Some(raw) =
            run_stdout_bounded("hyprctl", &["activewindow", "-j"], COMPOSITOR_TIMEOUT)
        && let Some(win) = parse_hyprland_focused(&raw)
    {
        return win;
    }

    if env_non_empty("SWAYSOCK")
        && let Some(raw) = run_stdout_bounded("swaymsg", &["-t", "get_tree"], COMPOSITOR_TIMEOUT)
        && let Some(win) = parse_sway_focused(&raw)
    {
        return win;
    }

    FocusedWindow::default()
}

pub fn classify_paste_shortcut(app_id: &str, mode: PasteMode) -> PasteShortcut {
    match mode {
        PasteMode::ClipboardOnly => PasteShortcut::ClipboardOnly,
        PasteMode::Terminal => PasteShortcut::CtrlShiftV,
        PasteMode::Gui => PasteShortcut::CtrlV,
        PasteMode::Auto => {
            if is_terminal_app_id(app_id) {
                PasteShortcut::CtrlShiftV
            } else {
                PasteShortcut::CtrlV
            }
        }
    }
}

fn is_terminal_app_id(app_id: &str) -> bool {
    let lower = app_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower == "foot" || lower.starts_with("foot-") || lower == "footclient" {
        return true;
    }
    matches!(
        lower.as_str(),
        "kitty"
            | "alacritty"
            | "com.mitchellh.ghostty"
            | "ghostty"
            | "org.wezfurlong.wezterm"
            | "wezterm"
            | "org.codeberg.dnkl.foot"
            | "konsole"
            | "org.gnome.terminal"
            | "org.gnome.console"
            | "xfce4-terminal"
            | "rio"
            | "contour"
            | "st"
            | "urxvt"
            | "xterm"
    )
}

pub fn inject_text(text: &str, shortcut: PasteShortcut) -> Result<(), VoxError> {
    inject_text_with_options(text, shortcut, false)
}

pub fn inject_text_with_options(
    text: &str,
    shortcut: PasteShortcut,
    auto_enter: bool,
) -> Result<(), VoxError> {
    inject_text_with_tools_and_options(text, shortcut, auto_enter, "wl-copy", "wtype", "ydotool")
}

pub fn inject_text_with_tools(
    text: &str,
    shortcut: PasteShortcut,
    wl_copy_bin: &str,
    wtype_bin: &str,
    ydotool_bin: &str,
) -> Result<(), VoxError> {
    inject_text_with_tools_and_options(text, shortcut, false, wl_copy_bin, wtype_bin, ydotool_bin)
}

pub fn inject_text_with_tools_and_options(
    text: &str,
    shortcut: PasteShortcut,
    auto_enter: bool,
    wl_copy_bin: &str,
    wtype_bin: &str,
    ydotool_bin: &str,
) -> Result<(), VoxError> {
    if text.is_empty() {
        return Ok(());
    }

    copy_to_clipboard(wl_copy_bin, text)?;

    if shortcut == PasteShortcut::ClipboardOnly {
        return Ok(());
    }

    std::thread::sleep(CLIPBOARD_SETTLE_DELAY);

    let wtype_args: &[&str] = match shortcut {
        PasteShortcut::CtrlShiftV => &[
            "-M", "ctrl", "-M", "shift", "-k", "v", "-m", "shift", "-m", "ctrl",
        ],
        PasteShortcut::CtrlV => &["-M", "ctrl", "-k", "v", "-m", "ctrl"],
        PasteShortcut::ClipboardOnly => return Ok(()),
    };

    let used_ydotool = match run_paste_tool(wtype_bin, wtype_args, PASTE_CMD_TIMEOUT) {
        Ok(()) => false,
        Err(PasteToolError::NotFound) => {
            let ydotool_args: &[&str] = match shortcut {
                PasteShortcut::CtrlShiftV => {
                    &["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"]
                }
                PasteShortcut::CtrlV => &["key", "29:1", "47:1", "47:0", "29:0"],
                PasteShortcut::ClipboardOnly => return Ok(()),
            };
            run_paste_tool(ydotool_bin, ydotool_args, PASTE_CMD_TIMEOUT).map_err(
                |err| match err {
                    PasteToolError::NotFound => VoxError::Inject(
                        "neither wtype nor ydotool found in PATH; copied text to clipboard"
                            .to_string(),
                    ),
                    PasteToolError::Failed(msg) => VoxError::Inject(msg),
                },
            )?;
            true
        }
        Err(PasteToolError::Failed(msg)) => return Err(VoxError::Inject(msg)),
    };

    if auto_enter {
        // Brief settle delay so target app finishes processing clipboard paste before Return.
        std::thread::sleep(ENTER_SETTLE_DELAY);
        let enter_res = if used_ydotool {
            run_paste_tool(ydotool_bin, &["key", "28:1", "28:0"], PASTE_CMD_TIMEOUT)
        } else {
            run_paste_tool(wtype_bin, &["-k", "Return"], PASTE_CMD_TIMEOUT)
        };
        enter_res.map_err(|err| match err {
            PasteToolError::NotFound => {
                VoxError::Inject("paste tool missing when sending Enter".to_string())
            }
            PasteToolError::Failed(msg) => VoxError::Inject(msg),
        })?;
    }

    Ok(())
}

enum PasteToolError {
    NotFound,
    Failed(String),
}

fn copy_to_clipboard(wl_copy_bin: &str, text: &str) -> Result<(), VoxError> {
    let mut child = Command::new(wl_copy_bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| VoxError::Inject(format!("failed to spawn wl-copy: {err}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|err| VoxError::Inject(format!("failed writing to wl-copy stdin: {err}")))?;
        let _ = stdin.flush();
    }

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(VoxError::Inject(format!("wl-copy exited with {status}")));
            }
            Ok(None) => {
                if started.elapsed() >= PASTE_CMD_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(VoxError::Inject("wl-copy timed out".to_string()));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(VoxError::Inject(format!("wl-copy wait error: {err}")));
            }
        }
    }
}

fn run_paste_tool(program: &str, args: &[&str], timeout: Duration) -> Result<(), PasteToolError> {
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(err) if err.kind() == ErrorKind::NotFound => return Err(PasteToolError::NotFound),
        Err(err) => {
            return Err(PasteToolError::Failed(format!(
                "failed to spawn {program}: {err}"
            )));
        }
    };

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut err_buf = String::new();
                if let Some(stderr) = child.stderr.take() {
                    let _ = stderr.take(512).read_to_string(&mut err_buf);
                }
                return Err(PasteToolError::Failed(format!(
                    "{program} failed ({status}): {}",
                    err_buf.trim()
                )));
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(PasteToolError::Failed(format!("{program} timed out")));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PasteToolError::Failed(format!(
                    "{program} wait error: {err}"
                )));
            }
        }
    }
}

fn run_stdout_bounded(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .by_ref()
            .take(MAX_COMPOSITOR_STDOUT_BYTES)
            .read_to_end(&mut buf);
        buf
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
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

fn env_non_empty(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.trim().is_empty())
}

fn json_positive_u32(val: Option<&Value>) -> Option<u32> {
    val?.as_u64()
        .filter(|&n| n > 0)
        .and_then(|n| u32::try_from(n).ok())
}
