use std::collections::HashSet;
use std::process::{Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::error::VoxError;

const DEFAULT_ADB_CMD_TIMEOUT: Duration = Duration::from_secs(3);
const ADB_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportKind {
    Usb,
    Wifi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdbDevice {
    pub serial: String,
    pub transport: TransportKind,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MdnsKind {
    Connect,
    Pairing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdnsService {
    pub name: String,
    pub kind: MdnsKind,
    pub endpoint: String,
}

pub fn parse_adb_devices(raw: &str) -> Vec<AdbDevice> {
    let mut usb = Vec::new();
    let mut wifi = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") || trimmed.starts_with('*')
        {
            continue;
        }

        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        if state != "device" {
            continue;
        }

        let model = parts
            .find_map(|tok| tok.strip_prefix("model:"))
            .filter(|m| !m.is_empty())
            .map(str::to_string);

        let transport = classify_transport(serial);
        let dev = AdbDevice {
            serial: serial.to_string(),
            transport,
            model,
        };
        match transport {
            TransportKind::Usb => usb.push(dev),
            TransportKind::Wifi => wifi.push(dev),
        }
    }

    usb.extend(wifi);
    usb
}

pub fn parse_mdns_services(raw: &str) -> Vec<MdnsService> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("List of discovered")
            || trimmed.starts_with('*')
        {
            continue;
        }

        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }

        let name = parts[0];
        let service_type = parts[1].trim_end_matches('.');
        let endpoint = parts[2];

        let kind = match service_type {
            "_adb-tls-connect._tcp" => MdnsKind::Connect,
            "_adb-tls-pairing._tcp" => MdnsKind::Pairing,
            _ => continue,
        };

        if seen.insert((kind, endpoint.to_string())) {
            out.push(MdnsService {
                name: name.to_string(),
                kind,
                endpoint: endpoint.to_string(),
            });
        }
    }

    out
}

pub fn build_qr_pairing_payload(service: &str, password: &str) -> String {
    format!(
        "WIFI:T:ADB;S:{};P:{};;",
        escape_wifi_qr_field(service),
        escape_wifi_qr_field(password)
    )
}

pub fn generate_pairing_session() -> (String, String, String) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = u128::from(std::process::id());
    let mixed = nanos ^ (pid.rotate_left(37));
    let service = format!("studio-voxlink-{:06x}", (mixed & 0x00ff_ffff) as u32);
    let password = format!("{:08x}", ((mixed >> 24) & 0xffff_ffff) as u32);
    let payload = build_qr_pairing_payload(&service, &password);
    (service, password, payload)
}

pub async fn list_online_devices() -> Result<Vec<AdbDevice>, VoxError> {
    let out = run_adb(&["devices", "-l"], DEFAULT_ADB_CMD_TIMEOUT).await?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(VoxError::Adb(format!("adb devices failed: {stderr}")));
    }
    Ok(parse_adb_devices(&String::from_utf8_lossy(&out.stdout)))
}

pub async fn list_mdns_services() -> Result<Vec<MdnsService>, VoxError> {
    let out = run_adb(&["mdns", "services"], DEFAULT_ADB_CMD_TIMEOUT).await?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    Ok(parse_mdns_services(&String::from_utf8_lossy(&out.stdout)))
}

pub async fn connect_endpoint(endpoint: &str, timeout: Duration) -> Result<AdbDevice, VoxError> {
    let connect_res = run_adb(&["connect", endpoint], timeout).await;
    let devices = list_online_devices().await.unwrap_or_default();

    if let Some(dev) = devices.into_iter().find(|d| d.serial == endpoint) {
        return Ok(dev);
    }

    // Clean up failed/offline tcpip entries so `adb devices` stays clean.
    let _ = run_adb(&["disconnect", endpoint], ADB_DISCONNECT_TIMEOUT).await;

    match connect_res {
        Ok(out) => {
            let msg = format!(
                "{} {}",
                String::from_utf8_lossy(&out.stdout).trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            Err(VoxError::Adb(format!(
                "failed to connect to {endpoint}: {}",
                msg.trim()
            )))
        }
        Err(err) => Err(err),
    }
}

pub async fn discover_and_connect(timeout_per_ep: Duration) -> Result<AdbDevice, VoxError> {
    let online = list_online_devices().await?;
    if let Some(first) = online.into_iter().next() {
        return Ok(first);
    }

    let mdns = list_mdns_services().await.unwrap_or_default();
    let connect_eps: Vec<String> = mdns
        .into_iter()
        .filter(|s| s.kind == MdnsKind::Connect)
        .map(|s| s.endpoint)
        .collect();

    if connect_eps.is_empty() {
        return Err(VoxError::Adb(
            "no Android device connected via USB or ADB Wi-Fi mDNS".to_string(),
        ));
    }

    for ep in &connect_eps {
        let _ = run_adb(&["connect", ep], timeout_per_ep).await;
        if let Ok(devs) = list_online_devices().await
            && let Some(dev) = devs.into_iter().next()
        {
            return Ok(dev);
        }
        let _ = run_adb(&["disconnect", ep], ADB_DISCONNECT_TIMEOUT).await;
    }

    Err(VoxError::Adb(
        "phone found via mDNS, but ADB TLS handshake failed (pair with `voxlink mic pair <ip:port> <code>`)"
            .to_string(),
    ))
}

pub async fn pair_with_code(
    endpoint: &str,
    code: &str,
    timeout: Duration,
) -> Result<String, VoxError> {
    let endpoint = endpoint.trim();
    let code = code.trim();
    if endpoint.is_empty() || code.is_empty() {
        return Err(VoxError::Adb(
            "pairing endpoint and 6-digit code must not be empty".to_string(),
        ));
    }

    let out = run_adb(&["pair", endpoint, code], timeout).await?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let combined = if stderr.is_empty() {
        stdout.clone()
    } else if stdout.is_empty() {
        stderr.clone()
    } else {
        format!("{stdout} ({stderr})")
    };

    if !out.status.success() || combined.to_lowercase().contains("failed") {
        return Err(VoxError::Adb(format!("adb pair failed: {combined}")));
    }

    Ok(combined)
}

fn classify_transport(serial: &str) -> TransportKind {
    if serial.contains(':') || serial.contains("_adb-tls-") {
        TransportKind::Wifi
    } else {
        TransportKind::Usb
    }
}

fn escape_wifi_qr_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | ';' | ':' | ',') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

async fn run_adb(args: &[&str], timeout: Duration) -> Result<Output, VoxError> {
    let child = Command::new("adb")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| VoxError::Adb(format!("failed to spawn adb: {err}")))?;

    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(err)) => Err(VoxError::Adb(format!("adb execution error: {err}"))),
        Err(_) => Err(VoxError::Adb(format!(
            "adb {} timed out after {}ms",
            args.first().copied().unwrap_or(""),
            timeout.as_millis()
        ))),
    }
}
