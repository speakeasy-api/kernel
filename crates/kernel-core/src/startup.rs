use crate::mesh;

#[cfg(desktop)]
pub(crate) fn data_dir() -> Result<std::path::PathBuf, String> {
    #[cfg(target_os = "macos")]
    let root = std::env::home_dir().map(|p| p.join("Library/Application Support"));
    #[cfg(target_os = "windows")]
    let root = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|p| p.join(".local/share")));
    Ok(root
        .ok_or("Missing application data directory")?
        .join("com.danielkov.kernel"))
}

/// Each live session is a child process with three pipes; the default limit of
/// 256 descriptors for a macOS app would cap the client near eighty sessions.
#[cfg(all(desktop, unix))]
pub(crate) fn raise_descriptor_limit() {
    unsafe {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            let wanted = limit.rlim_max.min(10_240);
            if limit.rlim_cur < wanted {
                limit.rlim_cur = wanted;
                libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
            }
        }
    }
}

/// Apps opened from Finder or the Dock get launchd's bare PATH, which has none
/// of the places a shell would find `kit` in (`~/.cargo/bin`, Homebrew, ...).
/// Ask the user's login shell for its PATH once, before any thread exists.
#[cfg(all(desktop, unix))]
pub(crate) fn adopt_shell_path() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    const MARK: &str = "__KERNEL_PATH__";
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let Ok(mut child) = Command::new(shell)
        .args(["-ilc", &format!("printf '{MARK}%s{MARK}' \"$PATH\"")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    // A slow or hanging shell profile must not keep the window from opening.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
    let mut output = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut output);
    }
    // Profiles may print banners; only the text between the markers is the PATH.
    if let Some(path) = output.split(MARK).nth(1).filter(|path| !path.is_empty()) {
        std::env::set_var("PATH", path);
    }
}

#[cfg(desktop)]
pub fn daemon() -> Result<(), String> {
    let mut args = std::env::args().skip(2).collect::<Vec<_>>();
    if args == ["--enroll"] {
        return tokio::runtime::Runtime::new()
            .map_err(|e| e.to_string())?
            .block_on(mesh::daemon::enroll());
    }
    let pair = args.iter().any(|s| s == "--pair");
    let forget = args.iter().any(|s| s == "--forget");
    args.retain(|s| s != "--pair" && s != "--forget");
    let key = std::env::var("KERNEL_MESH_KEY").ok();
    std::env::remove_var("KERNEL_MESH_KEY");
    tokio::runtime::Runtime::new()
        .map_err(|e| e.to_string())?
        .block_on(mesh::daemon::serve(args, key, pair, forget))
}

#[cfg(all(desktop, unix))]
pub fn session_host() -> std::io::Result<()> {
    raise_descriptor_limit();
    tokio::runtime::Runtime::new()?.block_on(mesh::keeper::serve())
}
