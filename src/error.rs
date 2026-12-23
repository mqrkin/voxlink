use thiserror::Error;

#[derive(Debug, Error)]
pub enum VoxError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("adb error: {0}")]
    Adb(String),
    #[error("timed out waiting for scrcpy audio stream to attach to virtual mic")]
    MicAttachTimeout,
    #[error("no microphone available")]
    NoMicrophone,
    #[error("recording too short to transcribe")]
    RecordingTooShort,
    #[error("audio error: {0}")]
    Audio(String),
    #[error("transcription HTTP error ({status}): {message}")]
    SttHttp { status: u16, message: String },
    #[error("transcription response parse error: {0}")]
    SttParse(String),
    #[error("paste injection error: {0}")]
    Inject(String),
    #[error("daemon IPC error: {0}")]
    Ipc(String),
    #[error("operation cancelled")]
    Cancelled,
}
