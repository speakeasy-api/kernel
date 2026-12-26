//! Read the local Tailscale inventory. Online means connected to Tailscale,
//! not that a peer runs Kernel or has authorized this machine.
use super::wire::address;
use serde::Serialize;
use serde_json::Value;
use std::{collections::HashSet, env, path::PathBuf, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

const MAX_STATUS: u64 = 8 * 1024 * 1024;
const UNAVAILABLE: &str = "Could not read Tailscale status. Check that Tailscale is running.";

#[derive(Serialize, Debug)]
pub struct Peer {
    pub ip: String,
    pub name: String,
    pub os: String,
    pub online: bool,
}

pub(super) fn cli() -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    #[cfg(target_os = "macos")]
    let fallback = Some(PathBuf::from(
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ));
    #[cfg(windows)]
    let fallback =
        env::var_os("ProgramFiles").map(|base| PathBuf::from(base).join("Tailscale").join(exe));
    #[cfg(not(any(target_os = "macos", windows)))]
    let fallback = None;
    env::split_paths(&crate::discovery::search_path())
        .map(|dir| dir.join(exe))
        .chain(fallback)
        .find(|path| path.is_absolute() && path.is_file())
}

pub(super) async fn status(path: PathBuf) -> Result<Vec<u8>, String> {
    let mut command = Command::new(path);
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let mut child = command
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| UNAVAILABLE)?;
    // Drain while the CLI runs: even small tailnets can exceed a pipe buffer.
    let mut bytes = Vec::new();
    let n = child
        .stdout
        .take()
        .ok_or(UNAVAILABLE)?
        .take(MAX_STATUS + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| UNAVAILABLE)?;
    if n as u64 > MAX_STATUS {
        return Err("Tailscale status exceeds the 8 MiB discovery limit.".into());
    }
    if !child.wait().await.map_err(|_| UNAVAILABLE)?.success() {
        return Err(UNAVAILABLE.into());
    }
    Ok(bytes)
}

fn label(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(char::is_control))
}

pub(super) fn hostname(peer: &Value) -> Option<&str> {
    label(&peer["HostName"])
        .filter(|name| !name.eq_ignore_ascii_case("localhost"))
        .or_else(|| {
            label(&peer["DNSName"])?
                .split('.')
                .next()
                .filter(|s| !s.is_empty())
        })
}

fn inventory(bytes: &[u8]) -> Result<Vec<Peer>, String> {
    let status: Value = serde_json::from_slice(bytes).map_err(|_| UNAVAILABLE)?;
    if status["BackendState"] != "Running" {
        return Err("Connect Tailscale to discover machines.".into());
    }
    let mut seen = HashSet::new();
    for local in [&status["Self"], &status] {
        if let Some(ips) = local["TailscaleIPs"].as_array() {
            seen.extend(ips.iter().filter_map(Value::as_str));
        }
    }
    let mut peers = Vec::new();
    if status["Peer"].is_null() {
        return Ok(peers);
    }
    for peer in status["Peer"].as_object().ok_or(UNAVAILABLE)?.values() {
        let Some(ip) = peer["TailscaleIPs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|ip| address(ip).is_ok())
        else {
            continue;
        };
        if !seen.insert(ip) {
            continue;
        }
        let name = hostname(peer).unwrap_or(ip);
        peers.push(Peer {
            ip: ip.into(),
            name: name.into(),
            os: label(&peer["OS"]).unwrap_or("Unknown").into(),
            online: peer["Online"] == true,
        });
    }
    peers.sort_by_cached_key(|p| (!p.online, p.name.to_lowercase(), p.ip.clone()));
    Ok(peers)
}

pub async fn mesh_discover() -> Result<Vec<Peer>, String> {
    let path = cli().ok_or("Install the Tailscale CLI to discover machines.")?;
    let bytes = timeout(Duration::from_secs(4), status(path))
        .await
        .map_err(|_| "Tailscale took too long to respond.")??;
    inventory(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_remote_tailnet_ipv4_addresses_are_listed_once() {
        let peers = inventory(
            br#"{
            "BackendState":"Running", "Self":{"TailscaleIPs":["100.64.0.1"]},
            "Peer":{
                "self":{"TailscaleIPs":["100.64.0.1"]},
                "bad":{"TailscaleIPs":["192.168.1.1","::1"]},
                "null":null,
                "a":{"TailscaleIPs":["::1","100.64.0.2"]},
                "b":{"TailscaleIPs":["100.64.0.2"]}
            }
        }"#,
        )
        .unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].name, "100.64.0.2");
        assert!(!peers[0].online);
    }

    #[test]
    fn online_first_with_magic_dns_fallback() {
        let peers = inventory(br#"{"BackendState":"Running","Peer":{
            "a":{"HostName":"A","Online":false,"TailscaleIPs":["100.64.0.3"]},
            "b":{"HostName":"localhost","DNSName":"mini.tail.net.","OS":"macOS","Online":true,"TailscaleIPs":["100.64.0.2"]}
        }}"#).unwrap();
        assert_eq!(peers[0].name, "mini");
        assert_eq!(peers[0].os, "macOS");
        assert_eq!(peers[1].name, "A");
    }

    #[test]
    fn disconnected_and_malformed_status_are_not_empty_tailnets() {
        assert!(inventory(br#"{"BackendState":"Stopped"}"#).is_err());
        assert!(inventory(b"not JSON").is_err());
        assert!(inventory(br#"{"BackendState":"Running","Peer":null}"#)
            .unwrap()
            .is_empty());
    }
}
