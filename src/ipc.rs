use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::daemon::DaemonStatus;
use crate::error::VoxError;
use crate::git_context::GitContext;
use crate::history::HistoryEntry;

const MAX_IPC_LINE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    Toggle,
    RecordStart,
    RecordStop,
    Cancel,
    MicStart { target: Option<String> },
    MicStop,
    MicPair { endpoint: String, code: String },
    GetContext,
    ListHistory { query: Option<String>, limit: usize },
    DeleteHistory { id: i64 },
    ClearHistory,
    ReloadConfig,
    ModelDownload,
    ModelCancelDownload,
    ModelDelete,
    Subscribe,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum IpcResponse {
    Status(DaemonStatus),
    Ok { message: String },
    Context(GitContext),
    History(Vec<HistoryEntry>),
    Error { message: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum DaemonEvent {
    StateChanged(DaemonStatus),
    RmsLevel {
        rms: f32,
        db: f32,
    },
    DictationDone(HistoryEntry),
    ModelProgress(crate::parakeet::ModelStatus),
    Toast {
        level: String,
        title: String,
        body: String,
    },
}

pub fn default_socket_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("VOXLINK_SOCKET") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = runtime_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("voxlink").join("daemon.sock");
        }
    }
    let uid = unsafe { libc::geteuid() };
    std::env::temp_dir()
        .join(format!("voxlink-{uid}"))
        .join("daemon.sock")
}

pub async fn send_request(
    socket_path: &Path,
    req: IpcRequest,
    timeout: Duration,
) -> Result<IpcResponse, VoxError> {
    let fut = async {
        let mut stream = UnixStream::connect(socket_path).await.map_err(|err| {
            VoxError::Ipc(format!(
                "failed to connect to daemon socket {}: {err}",
                socket_path.display()
            ))
        })?;

        let mut payload = serde_json::to_string(&req)
            .map_err(|err| VoxError::Ipc(format!("failed to serialize IPC request: {err}")))?;
        payload.push('\n');

        stream
            .write_all(payload.as_bytes())
            .await
            .map_err(|err| VoxError::Ipc(format!("failed to write IPC request: {err}")))?;
        stream
            .flush()
            .await
            .map_err(|err| VoxError::Ipc(format!("failed to flush IPC request: {err}")))?;

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let bytes = (&mut reader)
            .take(MAX_IPC_LINE_BYTES)
            .read_line(&mut line)
            .await
            .map_err(|err| VoxError::Ipc(format!("failed to read IPC response: {err}")))?;

        if bytes == 0 {
            return Err(VoxError::Ipc(
                "daemon closed connection before sending response".to_string(),
            ));
        }

        serde_json::from_str::<IpcResponse>(line.trim())
            .map_err(|err| VoxError::Ipc(format!("invalid IPC response JSON: {err}")))
    };

    match tokio::time::timeout(timeout, fut).await {
        Ok(res) => res,
        Err(_) => Err(VoxError::Ipc(format!(
            "IPC request timed out after {}ms",
            timeout.as_millis()
        ))),
    }
}

pub struct EventSubscription {
    reader: BufReader<OwnedReadHalf>,
    _write_half: OwnedWriteHalf,
}

impl EventSubscription {
    pub async fn connect(socket_path: &Path, timeout: Duration) -> Result<Self, VoxError> {
        let fut = async {
            let stream = UnixStream::connect(socket_path).await.map_err(|err| {
                VoxError::Ipc(format!(
                    "failed to connect to daemon socket {}: {err}",
                    socket_path.display()
                ))
            })?;
            let (read_half, mut write_half) = stream.into_split();
            let mut payload = serde_json::to_string(&IpcRequest::Subscribe)
                .map_err(|err| VoxError::Ipc(format!("serialize subscribe failed: {err}")))?;
            payload.push('\n');
            write_half
                .write_all(payload.as_bytes())
                .await
                .map_err(|err| VoxError::Ipc(format!("write subscribe failed: {err}")))?;
            write_half
                .flush()
                .await
                .map_err(|err| VoxError::Ipc(format!("flush subscribe failed: {err}")))?;

            Ok(Self {
                reader: BufReader::new(read_half),
                _write_half: write_half,
            })
        };

        match tokio::time::timeout(timeout, fut).await {
            Ok(res) => res,
            Err(_) => Err(VoxError::Ipc(format!(
                "IPC subscribe timed out after {}ms",
                timeout.as_millis()
            ))),
        }
    }

    pub async fn next_event(&mut self) -> Result<Option<DaemonEvent>, VoxError> {
        let mut line = String::new();
        let bytes = (&mut self.reader)
            .take(MAX_IPC_LINE_BYTES)
            .read_line(&mut line)
            .await
            .map_err(|err| VoxError::Ipc(format!("failed reading daemon event: {err}")))?;
        if bytes == 0 {
            return Ok(None);
        }
        let ev = serde_json::from_str::<DaemonEvent>(line.trim())
            .map_err(|err| VoxError::Ipc(format!("invalid daemon event JSON: {err}")))?;
        Ok(Some(ev))
    }
}
