//! Distinguish a Tailscale tunnel from carrier NAT on a physical interface.
use super::address;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tailnet {
    pub id: String,
    pub name: String,
}

impl Tailnet {
    /// Older Tailscale versions have no stable ID, so the name stands in for it.
    pub fn same(&self, other: &Self) -> bool {
        self.id == other.id
            || (self.name == other.name && (self.id == self.name || other.id == other.name))
    }
}

/// The login of the person whose device has this address. A device that belongs to
/// a tag instead of a person has none.
#[cfg(desktop)]
pub(super) async fn login(ip: String) -> Option<String> {
    let mut command = tokio::process::Command::new(super::discovery::cli()?);
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let run = command
        .args(["whois", "--json", &ip])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(std::time::Duration::from_secs(4), run).await;
    let output = output.ok()?.ok().filter(|o| o.status.success())?;
    person(&output.stdout)
}

#[cfg(desktop)]
fn person(bytes: &[u8]) -> Option<String> {
    let found: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let tagged = found["Node"]["Tags"]
        .as_array()
        .is_some_and(|t| !t.is_empty());
    let login = found["UserProfile"]["LoginName"].as_str()?.trim();
    let valid = !login.is_empty() && !login.contains(char::is_control);
    (!tagged && valid).then(|| login.to_owned())
}

/// What Tailscale says about the connected tailnet.
#[cfg_attr(mobile, allow(dead_code))]
pub(super) enum Lookup {
    Known(Tailnet, Option<String>),
    /// There is nothing to ask on this device.
    Unavailable,
    /// It did not answer, or it was changing over. Ask again soon.
    Failed,
}

#[cfg(mobile)]
pub(super) async fn lookup(_: &str) -> Lookup {
    Lookup::Unavailable
}

#[cfg(desktop)]
pub(super) async fn lookup(local: &str) -> Lookup {
    use super::discovery;
    let Some(cli) = discovery::cli() else {
        return Lookup::Unavailable;
    };
    let limit = std::time::Duration::from_secs(3);
    match tokio::time::timeout(limit, discovery::status(cli)).await {
        Ok(Ok(bytes)) => {
            identify(&bytes, local).map_or(Lookup::Failed, |(net, name)| Lookup::Known(net, name))
        }
        _ => Lookup::Failed,
    }
}

#[cfg(desktop)]
fn identify(bytes: &[u8], local: &str) -> Option<(Tailnet, Option<String>)> {
    let status: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    // During a switch the answer can still describe the previous tailnet.
    let own = status["Self"]["TailscaleIPs"].as_array()?;
    if status["BackendState"] != "Running" || !own.iter().any(|ip| ip == local) {
        return None;
    }
    let tailnet = &status["CurrentTailnet"];
    let text = |key: &str| tailnet[key].as_str().filter(|s| !s.is_empty());
    let name = text("Name").or_else(|| text("MagicDNSSuffix"))?;
    let hostname = super::discovery::hostname(&status["Self"]).map(str::to_owned);
    Some((
        Tailnet {
            id: text("StableID").unwrap_or(name).into(),
            name: name.into(),
        },
        hostname,
    ))
}

pub(crate) fn local_ip() -> Option<String> {
    let interfaces = if_addrs::get_if_addrs().ok()?;
    let active: Vec<_> = interfaces
        .iter()
        .filter(|i| i.is_oper_up() && !i.is_loopback())
        .map(|i| (i.name.as_str(), i.ip()))
        .collect();
    select(&active, cli_address)
}

fn select(active: &[(&str, IpAddr)], fallback: impl FnOnce() -> Option<String>) -> Option<String> {
    let mut candidates = Vec::new();
    for (name, ip) in active {
        let IpAddr::V4(ip) = ip else { continue };
        let ip = ip.to_string();
        if address(&ip).is_err() {
            continue;
        }
        // Apple and Android VPN interfaces have generic names (utunN, tunN).
        // Only use the Tailscale IPv6 prefix as evidence on the *same* link.
        let named = name.to_ascii_lowercase().starts_with("tailscale");
        let paired = active.iter().any(|(other, addr)| {
            name == other
                && matches!(addr, IpAddr::V6(v6) if v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0])
        });
        candidates.push(((named, paired), ip));
    }
    candidates.sort_unstable_by_key(|(rank, _)| std::cmp::Reverse(*rank));
    let (rank, best) = candidates.first()?;
    if *rank != (false, false) && !candidates.get(1).is_some_and(|(next, _)| next == rank) {
        return Some(best.clone());
    }
    // The CLI may disambiguate IPv4-only or multiple tunnels. Never accept a
    // remembered address from a disconnected daemon if it isn't active now.
    let confirmed = fallback()?;
    candidates
        .iter()
        .any(|(_, ip)| *ip == confirmed)
        .then_some(confirmed)
}

#[cfg(mobile)]
fn cli_address() -> Option<String> {
    None
}

#[cfg(desktop)]
fn cli_address() -> Option<String> {
    use std::{
        sync::Mutex,
        time::{Duration, Instant},
    };
    static LAST: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
    let mut last = LAST.lock().ok()?;
    if let Some((at, result)) = &*last {
        if at.elapsed() < Duration::from_secs(30) {
            return result.clone();
        }
    }
    let result = read_cli();
    *last = Some((Instant::now(), result.clone()));
    result
}

#[cfg(desktop)]
fn read_cli() -> Option<String> {
    use std::{
        env,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let exe = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    let path = env::split_paths(&crate::discovery::search_path())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(exe))
        .find(|path| path.is_file())?;
    let mut command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .args(["ip", "-4"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    String::from_utf8(output.stdout)
        .ok()?
        .lines()
        .find(|line| address(line).is_ok())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(desktop)]
    #[test]
    fn only_a_person_can_be_a_guest() {
        let who = |tags: serde_json::Value| {
            let found = serde_json::json!({"Node":{"Tags":tags},
                "UserProfile":{"LoginName":"sam@work.example"}});
            person(&serde_json::to_vec(&found).unwrap())
        };
        assert_eq!(
            who(serde_json::Value::Null).as_deref(),
            Some("sam@work.example")
        );
        assert_eq!(who(serde_json::json!(["tag:ci"])), None);
        assert_eq!(person(b"no such peer"), None);
    }

    #[cfg(desktop)]
    #[test]
    fn a_tailnet_is_known_by_its_own_id() {
        let status = |id: &str, ip: &str| {
            serde_json::to_vec(&serde_json::json!({"BackendState":"Running",
                "Self":{"HostName":"work-mac","TailscaleIPs":[ip, "fd7a::1"]},
                "CurrentTailnet":{"Name":"work.example","StableID":id}}))
            .unwrap()
        };
        let (known, hostname) = identify(&status("T1", "100.64.1.1"), "100.64.1.1").unwrap();
        assert_eq!(hostname.as_deref(), Some("work-mac"));
        assert_eq!(
            (known.id.as_str(), known.name.as_str()),
            ("T1", "work.example")
        );
        // An answer from before the switch.
        assert!(identify(&status("T1", "100.64.9.9"), "100.64.1.1").is_none());
        // An older Tailscale. Its update must not look like another tailnet.
        let (old, _) = identify(&status("", "100.64.1.1"), "100.64.1.1").unwrap();
        assert!(old.same(&known) && known.same(&old));
        let other = Tailnet {
            id: "T2".into(),
            name: "work.example".into(),
        };
        assert!(!other.same(&known));
    }

    #[test]
    fn named_adapter_beats_generic_cgnat() {
        let links = [
            ("en0", "100.100.0.1".parse().unwrap()),
            ("Tailscale", "100.64.0.8".parse().unwrap()),
        ];
        assert_eq!(select(&links, || None).as_deref(), Some("100.64.0.8"));
    }

    #[test]
    fn mobile_vpn_evidence_must_be_on_the_same_link() {
        let links = [
            ("tun0", "100.120.2.4".parse().unwrap()),
            ("tun0", "fd7a:115c:a1e0::5".parse().unwrap()),
            ("rmnet0", "100.96.2.5".parse().unwrap()),
        ];
        assert_eq!(select(&links, || None).as_deref(), Some("100.120.2.4"));
    }

    #[test]
    fn generic_cgnat_requires_independent_confirmation() {
        let links = [("utun1", "100.96.1.2".parse().unwrap())];
        assert_eq!(select(&links, || None), None);
        assert_eq!(select(&links, || Some("100.96.1.1".into())), None);
        assert_eq!(
            select(&links, || Some("100.96.1.2".into())).as_deref(),
            Some("100.96.1.2")
        );
    }

    #[test]
    fn no_active_tailnet_ipv4() {
        assert_eq!(select(&[], || None), None);
        let links = [
            ("tailscale0", "192.168.1.5".parse().unwrap()),
            ("utun2", "fd7a:115c:a1e0::1".parse().unwrap()),
        ];
        assert_eq!(select(&links, || None), None);
    }
}
