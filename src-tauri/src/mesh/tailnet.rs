//! Distinguish a Tailscale tunnel from carrier NAT on a physical interface.
use super::address;
use std::net::IpAddr;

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
