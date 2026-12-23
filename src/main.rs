use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use clap::Parser;
use tokio_util::sync::CancellationToken;

use voxlink::adb;
use voxlink::audio;
use voxlink::cli::{Cli, Command, HistoryCmd, MicCmd, ModelCmd};
use voxlink::config::{Config, SttProvider};
use voxlink::daemon::{self, DaemonOptions};
use voxlink::error::VoxError;
use voxlink::git_context::{self, DEFAULT_PROMPT_MAX_CHARS};
use voxlink::history::HistoryStore;
use voxlink::inject;
use voxlink::ipc::{self, IpcRequest, IpcResponse};
use voxlink::mic::MicBridge;
use voxlink::parakeet::{self, ParakeetEngine};
use voxlink::stt::{SttClient, SttRequest};

const IPC_TIMEOUT: Duration = Duration::from_secs(3);
const MIC_IPC_TIMEOUT: Duration = Duration::from_secs(12);

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    if let Err(err) = run().await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), VoxError> {
    let cli = Cli::parse();
    let cfg = Config::load(&Config::default_path())?;
    let socket_path = ipc::default_socket_path();

    match cli.command {
        Command::Daemon => {
            let shutdown = CancellationToken::new();
            let sig_shutdown = shutdown.clone();
            tokio::spawn(async move {
                wait_for_shutdown_signal().await;
                sig_shutdown.cancel();
            });
            daemon::run_daemon(DaemonOptions::from_defaults(), shutdown).await
        }

        Command::Toggle => {
            let resp = ipc::send_request(&socket_path, IpcRequest::Toggle, IPC_TIMEOUT).await?;
            print_ipc_status_or_err(resp)
        }

        Command::Cancel => {
            let resp = ipc::send_request(&socket_path, IpcRequest::Cancel, IPC_TIMEOUT).await?;
            print_ipc_status_or_err(resp)
        }

        Command::Status => {
            match ipc::send_request(&socket_path, IpcRequest::Status, IPC_TIMEOUT).await {
                Ok(IpcResponse::Status(st)) => {
                    println!("Daemon: online");
                    println!("State: {:?}", st.state);
                    println!("Session: #{}", st.session_id);
                    println!("Provider: {}", st.provider.as_str());
                    println!(
                        "Virtual mic: {} ({})",
                        st.mic.source_name,
                        if st.mic.active { "streaming" } else { "idle" }
                    );
                    if let Some(serial) = st.mic.device_serial.as_deref() {
                        println!("Device: {serial}");
                    }
                    if let Some(repo) = st.active_repo.as_deref() {
                        let branch = st.active_branch.as_deref().unwrap_or("-");
                        println!("Context: {repo} ({branch})");
                    }
                    if let Some(ms) = st.last_latency_ms {
                        println!("Last latency: {ms} ms");
                    }
                    let hk_state = if st.hotkey.active {
                        format!("active, {} keyboard(s)", st.hotkey.devices_grabbed)
                    } else if let Some(err) = st.hotkey.error.as_deref() {
                        format!("inactive: {err}")
                    } else {
                        "disabled".to_string()
                    };
                    println!(
                        "Hotkey: {} · {} ({hk_state})",
                        st.hotkey.mode.as_str(),
                        voxlink::hotkey::key_display_label_for_lang(
                            &st.hotkey.key,
                            cfg.ui_language,
                        ),
                    );
                    Ok(())
                }
                Ok(IpcResponse::Error { message }) => Err(VoxError::Ipc(message)),
                Ok(_) => Err(VoxError::Ipc(
                    "unexpected daemon status response".to_string(),
                )),
                Err(_) => {
                    println!("Daemon: offline");
                    println!("Socket: {}", socket_path.display());
                    println!("Provider: {}", cfg.provider.as_str());
                    println!("Virtual mic: {}", cfg.virtual_mic_name);
                    Ok(())
                }
            }
        }

        Command::Mic { cmd } => match cmd {
            MicCmd::Start { serial } | MicCmd::Ensure { serial } => {
                let resp = ipc::send_request(
                    &socket_path,
                    IpcRequest::MicStart { target: serial },
                    MIC_IPC_TIMEOUT,
                )
                .await?;
                print_ipc_status_or_err(resp)
            }
            MicCmd::Stop => {
                let resp =
                    ipc::send_request(&socket_path, IpcRequest::MicStop, MIC_IPC_TIMEOUT).await?;
                print_ipc_status_or_err(resp)
            }
            MicCmd::Status => {
                if let Ok(IpcResponse::Status(st)) =
                    ipc::send_request(&socket_path, IpcRequest::Status, IPC_TIMEOUT).await
                {
                    println!("Virtual mic: {}", st.mic.source_name);
                    println!("Streaming: {}", st.mic.active);
                    println!(
                        "Device: {}",
                        st.mic.device_serial.as_deref().unwrap_or("none")
                    );
                    println!(
                        "Hardware mic fallback: {}",
                        st.mic.fallback_hardware_source.as_deref().unwrap_or("none")
                    );
                    return Ok(());
                }

                let devices = adb::list_online_devices().await.unwrap_or_default();
                let mdns = adb::list_mdns_services().await.unwrap_or_default();
                let fallback =
                    MicBridge::detect_hardware_mic_fallback(Some(&cfg.virtual_mic_name)).await;
                println!("Virtual mic: {}", cfg.virtual_mic_name);
                println!("ADB online devices: {}", devices.len());
                for dev in devices {
                    println!(
                        "  {} ({:?}, model: {})",
                        dev.serial,
                        dev.transport,
                        dev.model.as_deref().unwrap_or("unknown")
                    );
                }
                println!("ADB mDNS services: {}", mdns.len());
                for svc in mdns {
                    println!("  {} [{:?}] {}", svc.name, svc.kind, svc.endpoint);
                }
                println!(
                    "Hardware mic fallback: {}",
                    fallback.as_deref().unwrap_or("none")
                );
                Ok(())
            }
            MicCmd::Pair { endpoint, code } => {
                let msg = adb::pair_with_code(&endpoint, &code, Duration::from_secs(10)).await?;
                println!("{msg}");
                Ok(())
            }
            MicCmd::Qr => {
                let (service, password, payload) = adb::generate_pairing_session();
                println!("Service:  {service}");
                println!("Password: {password}");
                println!("Payload:  {payload}");
                Ok(())
            }
        },

        Command::History { cmd } => match cmd {
            HistoryCmd::List { query, limit } => {
                let items = match ipc::send_request(
                    &socket_path,
                    IpcRequest::ListHistory {
                        query: query.clone(),
                        limit,
                    },
                    IPC_TIMEOUT,
                )
                .await
                {
                    Ok(IpcResponse::History(items)) => items,
                    _ => {
                        let store = HistoryStore::open_with_max_entries(
                            &HistoryStore::default_path(),
                            cfg.history_max_entries,
                        )?;
                        store.list(query.as_deref(), limit)?
                    }
                };
                if items.is_empty() {
                    println!("No dictation history entries.");
                } else {
                    for item in items {
                        println!("#{} [{}ms] {}", item.id, item.latency_ms, item.text);
                    }
                }
                Ok(())
            }
            HistoryCmd::Delete { id } => {
                if let Ok(IpcResponse::Ok { message }) =
                    ipc::send_request(&socket_path, IpcRequest::DeleteHistory { id }, IPC_TIMEOUT)
                        .await
                {
                    println!("{message}");
                    return Ok(());
                }
                let store = HistoryStore::open_with_max_entries(
                    &HistoryStore::default_path(),
                    cfg.history_max_entries,
                )?;
                if store.delete(id)? {
                    println!("Deleted entry #{id}");
                } else {
                    println!("Entry #{id} not found");
                }
                Ok(())
            }
            HistoryCmd::Clear => {
                if let Ok(IpcResponse::Ok { message }) =
                    ipc::send_request(&socket_path, IpcRequest::ClearHistory, IPC_TIMEOUT).await
                {
                    println!("{message}");
                    return Ok(());
                }
                let store = HistoryStore::open_with_max_entries(
                    &HistoryStore::default_path(),
                    cfg.history_max_entries,
                )?;
                let removed = store.clear()?;
                println!("Cleared {removed} history entries");
                Ok(())
            }
        },

        Command::Context => {
            let ctx =
                match ipc::send_request(&socket_path, IpcRequest::GetContext, IPC_TIMEOUT).await {
                    Ok(IpcResponse::Context(ctx)) => ctx,
                    _ => {
                        let win = inject::detect_focused_window();
                        let cwd = win
                            .pid
                            .and_then(git_context::resolve_cwd_for_pid)
                            .or_else(|| std::env::current_dir().ok())
                            .unwrap_or_else(|| std::path::PathBuf::from("."));
                        git_context::extract_git_context(
                            &cwd,
                            &cfg.custom_glossary,
                            DEFAULT_PROMPT_MAX_CHARS,
                        )
                    }
                };
            println!("Repo: {}", ctx.repo_name.as_deref().unwrap_or("none"));
            println!("Branch: {}", ctx.branch.as_deref().unwrap_or("none"));
            println!("Changed files: {}", ctx.changed_files.len());
            println!("Prompt: {}", ctx.prompt);
            Ok(())
        }

        Command::TestAudio { path } => {
            let upload = audio::prepare_upload_audio(
                &path,
                audio::upload_compress_threshold_for(cfg.provider),
            )?;
            let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            let ctx = git_context::extract_git_context(
                &cwd,
                &cfg.custom_glossary,
                DEFAULT_PROMPT_MAX_CHARS,
            );
            let req = SttRequest {
                audio: upload,
                prompt: ctx.prompt,
                language: cfg.language.clone(),
            };
            let res = if cfg.provider == SttProvider::Parakeet {
                let model_dir = cfg.effective_parakeet_model_dir();
                let glossary = cfg.custom_glossary.clone();
                tokio::task::spawn_blocking(move || {
                    ParakeetEngine::default().transcribe(
                        &model_dir,
                        req,
                        &glossary,
                        CancellationToken::new(),
                    )
                })
                .await
                .map_err(|err| VoxError::Audio(format!("Parakeet worker join error: {err}")))??
            } else {
                let client = SttClient::new(&cfg)?;
                client.transcribe(req, CancellationToken::new()).await?
            };
            if res.dropped_as_silence {
                println!("[{}ms] (silence)", res.latency_ms);
            } else {
                println!("[{}ms] {}", res.latency_ms, res.text);
            }
            Ok(())
        }

        Command::Model { cmd } => match cmd {
            ModelCmd::Status => {
                let model =
                    match ipc::send_request(&socket_path, IpcRequest::Status, IPC_TIMEOUT).await {
                        Ok(IpcResponse::Status(st)) => st.model,
                        _ => parakeet::inspect_model_dir(&cfg.effective_parakeet_model_dir()),
                    };
                println!("Model: parakeet-tdt-0.6b-v3-int8");
                println!("Installed: {}", if model.installed { "yes" } else { "no" });
                println!("Directory: {}", model.model_dir.display());
                println!(
                    "Size: {} / {} bytes",
                    model.bytes_on_disk, model.total_bytes
                );
                if model.downloading {
                    let pct = model
                        .downloaded_bytes
                        .saturating_mul(100)
                        .checked_div(model.total_bytes)
                        .unwrap_or(0)
                        .min(100);
                    println!("Downloading: {pct}%");
                }
                if let Some(err) = model.error.as_deref() {
                    println!("Error: {err}");
                }
                Ok(())
            }

            ModelCmd::Download => {
                if let Ok(IpcResponse::Status(st)) =
                    ipc::send_request(&socket_path, IpcRequest::Status, IPC_TIMEOUT).await
                    && st.model.downloading
                {
                    return Err(VoxError::Ipc(
                        "Parakeet model download is already running in daemon".to_string(),
                    ));
                }

                let shutdown = CancellationToken::new();
                let sig_shutdown = shutdown.clone();
                let sig_task = tokio::spawn(async move {
                    wait_for_shutdown_signal().await;
                    sig_shutdown.cancel();
                });

                let model_dir = cfg.effective_parakeet_model_dir();
                let last_pct = AtomicU64::new(u64::MAX);
                let dl_res = parakeet::download_model(&model_dir, shutdown, move |done, total| {
                    let pct = done
                        .saturating_mul(100)
                        .checked_div(total)
                        .unwrap_or(0)
                        .min(100);
                    let prev = last_pct.swap(pct, Ordering::Relaxed);
                    if prev != pct {
                        let done_mib = done as f64 / (1024.0 * 1024.0);
                        let total_mib = total as f64 / (1024.0 * 1024.0);
                        eprint!(
                            "\rDownloading Parakeet model: {pct:3}% ({done_mib:.1} / {total_mib:.1} MiB)"
                        );
                        let _ = std::io::stderr().flush();
                    }
                })
                .await;
                sig_task.abort();
                eprintln!();

                let st = dl_res?;
                println!(
                    "Downloaded Parakeet model to {} ({} bytes)",
                    st.model_dir.display(),
                    st.bytes_on_disk
                );
                let _ =
                    ipc::send_request(&socket_path, IpcRequest::ReloadConfig, IPC_TIMEOUT).await;
                Ok(())
            }

            ModelCmd::Delete => {
                match ipc::send_request(&socket_path, IpcRequest::ModelDelete, IPC_TIMEOUT).await {
                    Ok(IpcResponse::Status(st)) => {
                        println!("Deleted Parakeet model in {}", st.model.model_dir.display());
                        Ok(())
                    }
                    Ok(IpcResponse::Ok { message }) => {
                        println!("{message}");
                        Ok(())
                    }
                    Ok(IpcResponse::Error { message }) => Err(VoxError::Ipc(message)),
                    Ok(other) => Err(VoxError::Ipc(format!("unexpected IPC response: {other:?}"))),
                    Err(_) => {
                        let model_dir = cfg.effective_parakeet_model_dir();
                        let freed = parakeet::delete_model_dir(&model_dir)?;
                        println!("Deleted Parakeet model ({freed} bytes freed)");
                        Ok(())
                    }
                }
            }
        },

        Command::Gui(args) => voxlink::gui::run_gui(args),
    }
}

fn print_ipc_status_or_err(resp: IpcResponse) -> Result<(), VoxError> {
    match resp {
        IpcResponse::Status(st) => {
            println!("State: {:?} (session #{})", st.state, st.session_id);
            Ok(())
        }
        IpcResponse::Ok { message } => {
            println!("{message}");
            Ok(())
        }
        IpcResponse::Error { message } => Err(VoxError::Ipc(message)),
        other => Err(VoxError::Ipc(format!("unexpected IPC response: {other:?}"))),
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = term {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
