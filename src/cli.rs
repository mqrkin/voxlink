use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "voxlink",
    version,
    about = "Android ADB/scrcpy PipeWire virtual mic and Git-aware Wayland voice dictation"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum Command {
    /// Run persistent background daemon for hotkey toggle/cancel and GUI IPC
    Daemon,
    /// Toggle voice dictation recording
    Toggle,
    /// Cancel active recording or in-flight transcription
    Cancel,
    /// Show daemon, virtual mic, and ADB device status
    Status,
    /// Manage Android ADB/scrcpy PipeWire virtual microphone
    Mic {
        #[command(subcommand)]
        cmd: MicCmd,
    },
    /// Launch native egui dashboard or floating HUD
    Gui(GuiArgs),
    /// Inspect or manage local SQLite dictation history
    History {
        #[command(subcommand)]
        cmd: HistoryCmd,
    },
    /// Print extracted Git-aware coding context for the focused window
    Context,
    /// Transcribe a local WAV/audio file for diagnostics
    TestAudio { path: PathBuf },
    /// Manage offline Parakeet speech-to-text model
    Model {
        #[command(subcommand)]
        cmd: ModelCmd,
    },
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum MicCmd {
    /// Start Android virtual mic bridge
    Start { serial: Option<String> },
    /// Ensure virtual mic bridge is running
    Ensure { serial: Option<String> },
    /// Stop managed virtual mic bridge
    Stop,
    /// Print virtual mic and ADB status
    Status,
    /// Pair Android Wireless Debugging endpoint with 6-digit code
    Pair { endpoint: String, code: String },
    /// Generate Android Wireless Debugging QR pairing payload
    Qr,
}

#[derive(Debug, Args, PartialEq, Eq)]
pub struct GuiArgs {
    /// Launch compact floating recording HUD pill
    #[arg(long)]
    pub hud: bool,
    /// Render headless offscreen screenshots into output directory
    #[arg(long)]
    pub screenshot: Option<PathBuf>,
    /// Override UI theme (dark|light)
    #[arg(long)]
    pub theme: Option<String>,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum HistoryCmd {
    /// List recent dictations
    List {
        #[arg(short, long)]
        query: Option<String>,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
    /// Delete a single history entry by ID
    Delete { id: i64 },
    /// Delete all dictation history entries
    Clear,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum ModelCmd {
    /// Show offline Parakeet model status and disk usage
    Status,
    /// Download and verify offline Parakeet INT8 model files
    Download,
    /// Delete downloaded offline Parakeet model files
    Delete,
}
