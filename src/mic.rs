use std::collections::{HashMap, HashSet};
use std::process::{Command as StdCommand, Output, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::{Child, Command};

use crate::adb::{self, AdbDevice, TransportKind};
use crate::error::VoxError;

const SUBPROC_TIMEOUT: Duration = Duration::from_secs(3);
const ATTACH_TIMEOUT: Duration = Duration::from_secs(8);
const ATTACH_POLL_INTERVAL: Duration = Duration::from_millis(80);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicStatus {
    pub active: bool,
    pub source_name: String,
    pub device_serial: Option<String>,
    pub device_model: Option<String>,
    pub transport: Option<TransportKind>,
    pub scrcpy_pid: Option<u32>,
    pub fallback_hardware_source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrcpyLinkInfo {
    pub client_id: u32,
    pub node_id: u32,
    pub node_name: String,
    pub linked_inputs: Vec<String>,
}

pub struct VirtualMicHandle {
    pub name: String,
    module_id: Option<u32>,
    owned: bool,
}

impl VirtualMicHandle {
    pub async fn ensure_virtual_mic(name: &str, description: &str) -> Result<Self, VoxError> {
        if source_exists(name).await? {
            return Ok(Self {
                name: name.to_string(),
                module_id: None,
                owned: false,
            });
        }

        let safe_desc = description.replace('"', "");
        let sink_arg = format!("sink_name={name}");
        let props_arg = format!("sink_properties=device.description=\"{safe_desc}\"");
        let out = run_cmd(
            "pactl",
            &[
                "load-module",
                "module-null-sink",
                "media.class=Audio/Source/Virtual",
                &sink_arg,
                "channel_map=front-left,front-right",
                &props_arg,
            ],
            SUBPROC_TIMEOUT,
        )
        .await?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(VoxError::Audio(format!(
                "pactl load-module failed for '{name}': {stderr}"
            )));
        }

        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let module_id = stdout.parse::<u32>().map_err(|_| {
            VoxError::Audio(format!(
                "unexpected pactl load-module output for '{name}': '{stdout}'"
            ))
        })?;

        let handle = Self {
            name: name.to_string(),
            module_id: Some(module_id),
            owned: true,
        };

        // PipeWire/WirePlumber publishes node ports asynchronously after pactl returns;
        // wait briefly so immediate pw-link / pw-record callers never race port creation.
        wait_for_virtual_mic_ports(name, Duration::from_secs(2)).await?;

        Ok(handle)
    }

    pub fn module_id(&self) -> Option<u32> {
        self.module_id
    }

    pub fn is_owned(&self) -> bool {
        self.owned
    }

    pub async fn unload(&mut self) -> Result<(), VoxError> {
        if !self.owned {
            return Ok(());
        }
        let Some(id) = self.module_id.take() else {
            return Ok(());
        };
        let id_str = id.to_string();
        let out = run_cmd("pactl", &["unload-module", &id_str], SUBPROC_TIMEOUT).await?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(VoxError::Audio(format!(
                "pactl unload-module {id} failed: {stderr}"
            )));
        }
        Ok(())
    }
}

impl Drop for VirtualMicHandle {
    fn drop(&mut self) {
        if self.owned
            && let Some(id) = self.module_id.take()
        {
            let _ = StdCommand::new("pactl")
                .args(["unload-module", &id.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

pub struct MicBridge {
    virtual_mic_name: String,
    virtual_mic: Option<VirtualMicHandle>,
    child: Option<Child>,
    device: Option<AdbDevice>,
    scrcpy_pid: Option<u32>,
}

impl MicBridge {
    pub async fn start(serial_opt: Option<&str>, virtual_mic_name: &str) -> Result<Self, VoxError> {
        let device = resolve_device(serial_opt).await?;
        let virtual_mic =
            VirtualMicHandle::ensure_virtual_mic(virtual_mic_name, "VoxLink Phone Mic").await?;

        let mut cmd = Command::new("scrcpy");
        cmd.args([
            "-s",
            &device.serial,
            "--no-video",
            "--no-control",
            "--no-window",
            "--audio-source=mic",
        ]);
        match device.transport {
            TransportKind::Wifi => {
                cmd.args([
                    "--audio-codec=opus",
                    "--audio-bit-rate=64K",
                    "--audio-buffer=40",
                    "--audio-output-buffer=10",
                ]);
            }
            TransportKind::Usb => {
                cmd.args([
                    "--audio-codec=raw",
                    "--audio-buffer=50",
                    "--audio-output-buffer=10",
                ]);
            }
        }

        cmd.env("SDL_AUDIODRIVER", "pipewire")
            .env("SDL_AUDIO_DRIVER", "pipewire")
            .env("PIPEWIRE_NODE", virtual_mic_name)
            .env("PIPEWIRE_PROPS", "{ node.autoconnect = false }")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        // Ensure owned child scrcpy terminates automatically if voxlink exits unexpectedly.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }

        let mut child = cmd
            .spawn()
            .map_err(|err| VoxError::Audio(format!("failed to spawn scrcpy: {err}")))?;
        let pid = child.id().ok_or(VoxError::MicAttachTimeout)?;

        let started = Instant::now();
        let mut linked_ports: HashSet<u32> = HashSet::new();
        let mut single_port_settle_polls: u8 = 0;

        while started.elapsed() < ATTACH_TIMEOUT {
            if let Ok(Some(_exit)) = child.try_wait() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(VoxError::MicAttachTimeout);
            }

            if let Ok(dump) = capture_pw_dump().await {
                // Defense-in-depth on every poll: disconnect any stray WirePlumber auto-links
                // (e.g. HDMI/headphones) so phone mic audio never echoes to speakers.
                let stray = find_stray_scrcpy_links(&dump, pid, virtual_mic_name);
                if !stray.is_empty() {
                    unlink_pipewire_pairs(&stray).await;
                }

                let ports = find_scrcpy_output_ports(&dump, pid);
                let pending: Vec<(u32, String)> = ports
                    .iter()
                    .filter(|(port_id, _)| !linked_ports.contains(port_id))
                    .cloned()
                    .collect();
                if !pending.is_empty() {
                    let newly_linked =
                        link_scrcpy_ports_to_virtual_mic(&pending, virtual_mic_name).await;
                    linked_ports.extend(newly_linked);
                }

                if all_scrcpy_ports_linked(&dump, pid, virtual_mic_name) {
                    // If only 1 port has appeared so far, allow one settle poll for stereo FR arrival.
                    if ports.len() >= 2 || single_port_settle_polls >= 1 {
                        return Ok(Self {
                            virtual_mic_name: virtual_mic_name.to_string(),
                            virtual_mic: Some(virtual_mic),
                            child: Some(child),
                            device: Some(device),
                            scrcpy_pid: Some(pid),
                        });
                    }
                    single_port_settle_polls += 1;
                }
            }

            tokio::time::sleep(ATTACH_POLL_INTERVAL).await;
        }

        let _ = child.kill().await;
        let _ = child.wait().await;
        Err(VoxError::MicAttachTimeout)
    }

    pub async fn stop(&mut self) -> Result<(), VoxError> {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        self.scrcpy_pid = None;
        self.device = None;
        Ok(())
    }

    /// Stops any owned `scrcpy` child and asynchronously unloads the owned PipeWire
    /// virtual mic module so a replacement `MicBridge::start` can cleanly claim ownership.
    pub async fn teardown(&mut self) -> Result<(), VoxError> {
        let _ = self.stop().await;
        if let Some(mut vmic) = self.virtual_mic.take() {
            vmic.unload().await?;
        }
        Ok(())
    }

    pub async fn is_streaming(&mut self) -> bool {
        let Some(pid) = self.scrcpy_pid else {
            return false;
        };
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        if !matches!(child.try_wait(), Ok(None)) {
            self.child = None;
            self.scrcpy_pid = None;
            return false;
        }

        match capture_pw_dump().await {
            Ok(dump) => parse_pw_dump_scrcpy_node(&dump, pid, &self.virtual_mic_name).is_some(),
            Err(_) => false,
        }
    }

    /// Low-latency (~4 ms) check used on the hot dictation path via `pw-link -l`
    /// instead of parsing the full `pw-dump` graph JSON.
    pub async fn is_streaming_fast(&mut self) -> bool {
        if self.scrcpy_pid.is_none() {
            return false;
        }
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        if !matches!(child.try_wait(), Ok(None)) {
            self.child = None;
            self.scrcpy_pid = None;
            return false;
        }

        match run_cmd("pw-link", &["-l"], SUBPROC_TIMEOUT).await {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                parse_pw_link_attached(&text, &self.virtual_mic_name)
            }
            _ => self.is_streaming().await,
        }
    }

    pub async fn status(&mut self) -> MicStatus {
        let active = self.is_streaming().await;
        let fallback_hardware_source =
            Self::detect_hardware_mic_fallback(Some(&self.virtual_mic_name)).await;
        MicStatus {
            active,
            source_name: self.virtual_mic_name.clone(),
            device_serial: self.device.as_ref().map(|d| d.serial.clone()),
            device_model: self.device.as_ref().and_then(|d| d.model.clone()),
            transport: self.device.as_ref().map(|d| d.transport),
            scrcpy_pid: if active { self.scrcpy_pid } else { None },
            fallback_hardware_source,
        }
    }

    pub async fn detect_hardware_mic_fallback(exclude_virtual_mic: Option<&str>) -> Option<String> {
        let out = run_cmd("pactl", &["list", "short", "sources"], SUBPROC_TIMEOUT)
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            let Some(name) = line.split('\t').nth(1).map(str::trim) else {
                continue;
            };
            if name.is_empty()
                || name.ends_with(".monitor")
                || name == "phonemic"
                || name == "voxlink_mic"
                || exclude_virtual_mic.is_some_and(|ex| ex == name)
            {
                continue;
            }
            return Some(name.to_string());
        }
        None
    }

    pub fn virtual_mic_handle_mut(&mut self) -> Option<&mut VirtualMicHandle> {
        self.virtual_mic.as_mut()
    }
}

pub fn parse_pw_link_attached(pw_link_output: &str, virtual_mic: &str) -> bool {
    let target_fl = format!("{virtual_mic}:input_FL");
    let target_fr = format!("{virtual_mic}:input_FR");
    let mut current_port = "";

    for raw_line in pw_link_output.lines() {
        if raw_line.trim().is_empty() {
            continue;
        }

        let is_indented = raw_line.starts_with(char::is_whitespace);
        let trimmed = raw_line.trim();
        if !is_indented {
            current_port = trimmed;
            continue;
        }

        if let Some(peer) = trimmed.strip_prefix("|<-").map(str::trim) {
            let on_target_mic = current_port == target_fl || current_port == target_fr;
            if on_target_mic && is_scrcpy_port(peer) {
                return true;
            }
        } else if let Some(peer) = trimmed.strip_prefix("|->").map(str::trim) {
            let peer_is_target_mic = peer == target_fl || peer == target_fr;
            if is_scrcpy_port(current_port) && peer_is_target_mic {
                return true;
            }
        }
    }

    false
}

pub fn parse_pw_dump_scrcpy_node(
    pw_dump_json: &str,
    scrcpy_pid: u32,
    virtual_mic: &str,
) -> Option<ScrcpyLinkInfo> {
    let items: Vec<Value> = serde_json::from_str(pw_dump_json).ok()?;

    let mut client_ids: HashSet<u32> = HashSet::new();
    for obj in &items {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Client") {
            continue;
        }
        let Some(id) = json_u32(obj.get("id")) else {
            continue;
        };
        let props = obj.pointer("/info/props");
        if prop_u32(props, "application.process.id") == Some(scrcpy_pid) {
            client_ids.insert(id);
        }
    }

    let mut mic_node_id: Option<u32> = None;
    let mut scrcpy_nodes: HashMap<u32, (u32, String)> = HashMap::new();

    for obj in &items {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(node_id) = json_u32(obj.get("id")) else {
            continue;
        };
        let props = obj.pointer("/info/props");
        let node_name = prop_str(props, "node.name").unwrap_or("");

        if node_name == virtual_mic {
            mic_node_id = Some(node_id);
        }

        let client_id = prop_u32(props, "client.id");
        let direct_pid = prop_u32(props, "application.process.id");
        let belongs_to_pid = direct_pid == Some(scrcpy_pid)
            || client_id.is_some_and(|cid| client_ids.contains(&cid));

        if belongs_to_pid {
            scrcpy_nodes.insert(node_id, (client_id.unwrap_or(0), node_name.to_string()));
        }
    }

    let mic_node_id = mic_node_id?;
    if scrcpy_nodes.is_empty() {
        return None;
    }

    let mut mic_input_ports: HashMap<u32, String> = HashMap::new();
    for obj in &items {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Port") {
            continue;
        }
        let Some(port_id) = json_u32(obj.get("id")) else {
            continue;
        };
        let props = obj.pointer("/info/props");
        if prop_u32(props, "node.id") != Some(mic_node_id) {
            continue;
        }
        let port_name = prop_str(props, "port.name").unwrap_or("");
        if port_name.starts_with("input_") {
            mic_input_ports.insert(port_id, port_name.to_string());
        }
    }

    let mut links_by_node: HashMap<u32, Vec<String>> = HashMap::new();
    for obj in &items {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Link") {
            continue;
        }
        let Some(info) = obj.get("info") else {
            continue;
        };
        if info.get("state").and_then(Value::as_str) == Some("error") {
            continue;
        }
        let Some(out_node) = json_u32(info.get("output-node-id")) else {
            continue;
        };
        let Some(in_node) = json_u32(info.get("input-node-id")) else {
            continue;
        };
        let Some(in_port) = json_u32(info.get("input-port-id")) else {
            continue;
        };

        if in_node == mic_node_id
            && scrcpy_nodes.contains_key(&out_node)
            && let Some(port_name) = mic_input_ports.get(&in_port)
        {
            links_by_node
                .entry(out_node)
                .or_default()
                .push(port_name.clone());
        }
    }

    let (node_id, mut linked_inputs) = links_by_node.into_iter().next()?;
    linked_inputs.sort();
    linked_inputs.dedup();
    let (client_id, node_name) = scrcpy_nodes.remove(&node_id)?;
    Some(ScrcpyLinkInfo {
        client_id,
        node_id,
        node_name,
        linked_inputs,
    })
}

fn find_scrcpy_output_ports(pw_dump_json: &str, scrcpy_pid: u32) -> Vec<(u32, String)> {
    let Ok(items) = serde_json::from_str::<Vec<Value>>(pw_dump_json) else {
        return Vec::new();
    };

    let client_ids: HashSet<u32> = items
        .iter()
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Client"))
        .filter(|o| {
            prop_u32(o.pointer("/info/props"), "application.process.id") == Some(scrcpy_pid)
        })
        .filter_map(|o| json_u32(o.get("id")))
        .collect();

    let node_ids: HashSet<u32> = items
        .iter()
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Node"))
        .filter(|o| {
            let props = o.pointer("/info/props");
            prop_u32(props, "application.process.id") == Some(scrcpy_pid)
                || prop_u32(props, "client.id").is_some_and(|cid| client_ids.contains(&cid))
        })
        .filter_map(|o| json_u32(o.get("id")))
        .collect();

    let mut ports = Vec::new();
    for obj in &items {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Port") {
            continue;
        }
        let Some(port_id) = json_u32(obj.get("id")) else {
            continue;
        };
        let props = obj.pointer("/info/props");
        let Some(nid) = prop_u32(props, "node.id") else {
            continue;
        };
        if !node_ids.contains(&nid) {
            continue;
        }
        let is_out = prop_str(props, "port.direction") == Some("out")
            || obj.pointer("/info/direction").and_then(Value::as_str) == Some("output");
        if !is_out {
            continue;
        }
        let channel = prop_str(props, "audio.channel")
            .or_else(|| prop_str(props, "port.name"))
            .unwrap_or("FL")
            .to_string();
        ports.push((port_id, channel));
    }

    ports
}

async fn link_scrcpy_ports_to_virtual_mic(ports: &[(u32, String)], virtual_mic: &str) -> Vec<u32> {
    let mut succeeded = Vec::new();
    for (idx, (port_id, channel)) in ports.iter().enumerate() {
        let target = if channel.ends_with("FR") || (idx == 1 && !channel.ends_with("FL")) {
            format!("{virtual_mic}:input_FR")
        } else {
            format!("{virtual_mic}:input_FL")
        };
        let port_str = port_id.to_string();
        if let Ok(out) = run_cmd("pw-link", &[&port_str, &target], SUBPROC_TIMEOUT).await
            && out.status.success()
        {
            succeeded.push(*port_id);
        }
    }
    succeeded
}

/// Returns `true` only when `scrcpy_pid` has at least one output port and every discovered
/// output port is actively linked into `virtual_mic`.
pub fn all_scrcpy_ports_linked(pw_dump_json: &str, scrcpy_pid: u32, virtual_mic: &str) -> bool {
    let ports = find_scrcpy_output_ports(pw_dump_json, scrcpy_pid);
    if ports.is_empty() {
        return false;
    }
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(pw_dump_json) else {
        return false;
    };
    let vmic_nodes: HashSet<u32> = items
        .iter()
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Node"))
        .filter(|o| prop_str(o.pointer("/info/props"), "node.name") == Some(virtual_mic))
        .filter_map(|o| json_u32(o.get("id")))
        .collect();
    if vmic_nodes.is_empty() {
        return false;
    }

    let linked_out_ports: HashSet<u32> = items
        .iter()
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Link"))
        .filter_map(|o| {
            let info = o.get("info");
            if info.and_then(|i| i.get("state")).and_then(Value::as_str) == Some("error") {
                return None;
            }
            let props = o.pointer("/info/props");
            let in_node = info
                .and_then(|i| json_u32(i.get("input-node-id")))
                .or_else(|| prop_u32(props, "link.input.node"))?;
            if !vmic_nodes.contains(&in_node) {
                return None;
            }
            info.and_then(|i| json_u32(i.get("output-port-id")))
                .or_else(|| prop_u32(props, "link.output.port"))
        })
        .collect();

    ports
        .iter()
        .all(|(port_id, _)| linked_out_ports.contains(port_id))
}

/// Returns `(output_port_id, input_port_id)` pairs linking `scrcpy_pid` to any PipeWire node
/// other than `virtual_mic` so WirePlumber never echoes the phone mic to speakers/headphones.
pub fn find_stray_scrcpy_links(
    pw_dump_json: &str,
    scrcpy_pid: u32,
    virtual_mic: &str,
) -> Vec<(u32, u32)> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(pw_dump_json) else {
        return Vec::new();
    };

    let client_ids: HashSet<u32> = items
        .iter()
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Client"))
        .filter(|o| {
            prop_u32(o.pointer("/info/props"), "application.process.id") == Some(scrcpy_pid)
        })
        .filter_map(|o| json_u32(o.get("id")))
        .collect();

    let scrcpy_nodes: HashSet<u32> = items
        .iter()
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Node"))
        .filter(|o| {
            let props = o.pointer("/info/props");
            prop_u32(props, "application.process.id") == Some(scrcpy_pid)
                || prop_u32(props, "client.id").is_some_and(|cid| client_ids.contains(&cid))
        })
        .filter_map(|o| json_u32(o.get("id")))
        .collect();

    let vmic_nodes: HashSet<u32> = items
        .iter()
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Node"))
        .filter(|o| prop_str(o.pointer("/info/props"), "node.name") == Some(virtual_mic))
        .filter_map(|o| json_u32(o.get("id")))
        .collect();

    let mut stray = Vec::new();
    for obj in &items {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Link") {
            continue;
        }
        let info = obj.get("info");
        let props = obj.pointer("/info/props");
        let out_node = info
            .and_then(|i| json_u32(i.get("output-node-id")))
            .or_else(|| prop_u32(props, "link.output.node"));
        let in_node = info
            .and_then(|i| json_u32(i.get("input-node-id")))
            .or_else(|| prop_u32(props, "link.input.node"));
        let out_port = info
            .and_then(|i| json_u32(i.get("output-port-id")))
            .or_else(|| prop_u32(props, "link.output.port"));
        let in_port = info
            .and_then(|i| json_u32(i.get("input-port-id")))
            .or_else(|| prop_u32(props, "link.input.port"));

        if let (Some(on), Some(in_n), Some(op), Some(ip)) = (out_node, in_node, out_port, in_port)
            && scrcpy_nodes.contains(&on)
            && !vmic_nodes.contains(&in_n)
        {
            stray.push((op, ip));
        }
    }
    stray
}

async fn unlink_pipewire_pairs(pairs: &[(u32, u32)]) {
    for (out_port, in_port) in pairs {
        let o = out_port.to_string();
        let i = in_port.to_string();
        let _ = run_cmd("pw-link", &["-d", &o, &i], SUBPROC_TIMEOUT).await;
    }
}

async fn resolve_device(serial_opt: Option<&str>) -> Result<AdbDevice, VoxError> {
    if let Some(serial) = serial_opt.map(str::trim).filter(|s| !s.is_empty()) {
        if serial.contains(':') {
            return adb::connect_endpoint(serial, SUBPROC_TIMEOUT).await;
        }
        let online = adb::list_online_devices().await?;
        return online
            .into_iter()
            .find(|d| d.serial == serial)
            .ok_or_else(|| VoxError::Adb(format!("device '{serial}' is not online")));
    }

    adb::discover_and_connect(SUBPROC_TIMEOUT).await
}

async fn source_exists(name: &str) -> Result<bool, VoxError> {
    let out = run_cmd("pactl", &["list", "short", "sources"], SUBPROC_TIMEOUT).await?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(VoxError::Audio(format!(
            "pactl list short sources failed: {stderr}"
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(stdout
        .lines()
        .any(|line| line.split('\t').nth(1).map(str::trim) == Some(name)))
}

async fn wait_for_virtual_mic_ports(name: &str, timeout: Duration) -> Result<(), VoxError> {
    let want_in = format!("{name}:input_FL");
    let want_cap = format!("{name}:capture_FL");
    let started = Instant::now();

    loop {
        if let Ok(out) = run_cmd("pw-link", &["-io"], SUBPROC_TIMEOUT).await
            && out.status.success()
        {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let has_in = stdout.lines().any(|l| l.trim() == want_in);
            let has_cap = stdout.lines().any(|l| l.trim() == want_cap);
            if has_in && has_cap {
                return Ok(());
            }
        }
        if started.elapsed() >= timeout {
            return Err(VoxError::Audio(format!(
                "timed out waiting for PipeWire ports on virtual mic '{name}'"
            )));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn capture_pw_dump() -> Result<String, VoxError> {
    let out = run_cmd("pw-dump", &[], SUBPROC_TIMEOUT).await?;
    if !out.status.success() {
        return Err(VoxError::Audio("pw-dump exited with error".to_string()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn is_scrcpy_port(port: &str) -> bool {
    let Some((node, _)) = port.split_once(':') else {
        return false;
    };
    let lower = node.to_ascii_lowercase();
    lower == "scrcpy" || lower.starts_with("scrcpy-") || lower.starts_with("scrcpy_")
}

fn prop_str<'a>(props: Option<&'a Value>, key: &str) -> Option<&'a str> {
    props?.get(key)?.as_str()
}

fn prop_u32(props: Option<&Value>, key: &str) -> Option<u32> {
    json_u32(props?.get(key))
}

fn json_u32(val: Option<&Value>) -> Option<u32> {
    match val? {
        Value::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        Value::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    }
}

async fn run_cmd(program: &str, args: &[&str], timeout: Duration) -> Result<Output, VoxError> {
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| VoxError::Audio(format!("failed to spawn {program}: {err}")))?;

    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(err)) => Err(VoxError::Audio(format!("{program} execution error: {err}"))),
        Err(_) => Err(VoxError::Audio(format!(
            "{program} timed out after {}ms",
            timeout.as_millis()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mic_bridge_teardown_releases_virtual_mic_ownership_for_replacement() {
        let mic_name = format!("voxlink_unit_handoff_{}", std::process::id());
        let first_vmic = VirtualMicHandle::ensure_virtual_mic(&mic_name, "VoxLink Unit Handoff")
            .await
            .expect("create first virtual mic");
        assert!(first_vmic.is_owned());
        assert!(first_vmic.module_id().is_some());

        // Negative control: calling ensure_virtual_mic while first_vmic is still loaded
        // yields an unowned handle (module_id == None) — proving teardown must happen first.
        let non_owning = VirtualMicHandle::ensure_virtual_mic(&mic_name, "VoxLink Unit Handoff")
            .await
            .expect("existing virtual mic lookup");
        assert!(!non_owning.is_owned());
        assert!(non_owning.module_id().is_none());
        drop(non_owning);

        let mut slot = Some(MicBridge {
            virtual_mic_name: mic_name.clone(),
            virtual_mic: Some(first_vmic),
            child: None,
            device: None,
            scrcpy_pid: None,
        });

        // Tear down old bridge BEFORE creating replacement (exact daemon reconnect path)
        if let Some(mut old) = slot.take() {
            old.teardown().await.expect("teardown old bridge");
            drop(old);
        }
        assert!(
            !source_exists(&mic_name).await.expect("check source absent"),
            "old virtual mic should be unloaded after teardown"
        );

        let second_vmic = VirtualMicHandle::ensure_virtual_mic(&mic_name, "VoxLink Unit Handoff")
            .await
            .expect("create replacement virtual mic");
        assert!(
            second_vmic.is_owned(),
            "replacement bridge must own recreated virtual mic"
        );
        assert!(
            second_vmic.module_id().is_some(),
            "replacement bridge must hold a valid PipeWire module id"
        );

        slot = Some(MicBridge {
            virtual_mic_name: mic_name.clone(),
            virtual_mic: Some(second_vmic),
            child: None,
            device: None,
            scrcpy_pid: None,
        });
        assert!(
            source_exists(&mic_name)
                .await
                .expect("check replacement source alive"),
            "replacement virtual mic must remain active in PipeWire"
        );

        // Final cleanup
        if let Some(mut live) = slot.take() {
            live.teardown().await.expect("final teardown");
        }
        assert!(
            !source_exists(&mic_name).await.expect("check final cleanup"),
            "virtual mic leaked after final teardown"
        );
    }

    #[test]
    fn find_stray_scrcpy_links_filters_out_virtual_mic() {
        let dump = r#"[
            {"id": 10, "type": "PipeWire:Interface:Client", "info": {"props": {"application.process.id": 4242}}},
            {"id": 20, "type": "PipeWire:Interface:Node", "info": {"props": {"client.id": 10, "node.name": "scrcpy"}}},
            {"id": 30, "type": "PipeWire:Interface:Node", "info": {"props": {"node.name": "voxlink_mic"}}},
            {"id": 40, "type": "PipeWire:Interface:Node", "info": {"props": {"node.name": "alsa_output.hdmi"}}},
            {"id": 100, "type": "PipeWire:Interface:Link", "info": {"output-node-id": 20, "input-node-id": 30, "output-port-id": 201, "input-port-id": 301}},
            {"id": 101, "type": "PipeWire:Interface:Link", "info": {"output-node-id": 20, "input-node-id": 40, "output-port-id": 201, "input-port-id": 401}},
            {"id": 102, "type": "PipeWire:Interface:Link", "info": {"output-node-id": 20, "input-node-id": 40, "output-port-id": 202, "input-port-id": 402}}
        ]"#;
        let stray = find_stray_scrcpy_links(dump, 4242, "voxlink_mic");
        assert_eq!(stray, vec![(201, 401), (202, 402)]);
    }

    #[test]
    fn all_scrcpy_ports_linked_requires_both_stereo_channels() {
        let partial_dump = r#"[
            {"id": 10, "type": "PipeWire:Interface:Client", "info": {"props": {"application.process.id": 4242}}},
            {"id": 20, "type": "PipeWire:Interface:Node", "info": {"props": {"client.id": 10, "node.name": "scrcpy"}}},
            {"id": 30, "type": "PipeWire:Interface:Node", "info": {"props": {"node.name": "voxlink_mic"}}},
            {"id": 201, "type": "PipeWire:Interface:Port", "info": {"props": {"node.id": 20, "port.direction": "out", "audio.channel": "FL"}}},
            {"id": 202, "type": "PipeWire:Interface:Port", "info": {"props": {"node.id": 20, "port.direction": "out", "audio.channel": "FR"}}},
            {"id": 100, "type": "PipeWire:Interface:Link", "info": {"output-node-id": 20, "input-node-id": 30, "output-port-id": 201, "input-port-id": 301}}
        ]"#;
        assert!(!all_scrcpy_ports_linked(partial_dump, 4242, "voxlink_mic"));

        let full_dump = r#"[
            {"id": 10, "type": "PipeWire:Interface:Client", "info": {"props": {"application.process.id": 4242}}},
            {"id": 20, "type": "PipeWire:Interface:Node", "info": {"props": {"client.id": 10, "node.name": "scrcpy"}}},
            {"id": 30, "type": "PipeWire:Interface:Node", "info": {"props": {"node.name": "voxlink_mic"}}},
            {"id": 201, "type": "PipeWire:Interface:Port", "info": {"props": {"node.id": 20, "port.direction": "out", "audio.channel": "FL"}}},
            {"id": 202, "type": "PipeWire:Interface:Port", "info": {"props": {"node.id": 20, "port.direction": "out", "audio.channel": "FR"}}},
            {"id": 100, "type": "PipeWire:Interface:Link", "info": {"output-node-id": 20, "input-node-id": 30, "output-port-id": 201, "input-port-id": 301}},
            {"id": 101, "type": "PipeWire:Interface:Link", "info": {"output-node-id": 20, "input-node-id": 30, "output-port-id": 202, "input-port-id": 302}}
        ]"#;
        assert!(all_scrcpy_ports_linked(full_dump, 4242, "voxlink_mic"));
    }
}
