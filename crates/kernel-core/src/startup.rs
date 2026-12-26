use crate::mesh;

#[cfg(desktop)]
pub(crate) fn data_dir() -> Result<std::path::PathBuf, String> {
    // Tests must never stage files or read rules next to an installed copy.
    if cfg!(test) {
        return Ok(std::env::temp_dir().join(format!("kernel-core-test-{}", std::process::id())));
    }
    Ok(data_root()?.join(crate::IDENTIFIER))
}

#[cfg(desktop)]
fn data_root() -> Result<std::path::PathBuf, String> {
    #[cfg(target_os = "macos")]
    let root = std::env::home_dir().map(|p| p.join("Library/Application Support"));
    #[cfg(target_os = "windows")]
    let root = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|p| p.join(".local/share")));
    root.ok_or_else(|| "Missing application data directory".into())
}

/// Move the data folder from the app's old identifier.
#[cfg(desktop)]
pub fn adopt_data() {
    #[cfg(all(unix, debug_assertions))]
    if crate::test_session_dir().is_some() {
        return;
    }
    if let Ok(root) = data_root() {
        #[cfg(unix)]
        let used = mesh::keeper::uses_old_data;
        #[cfg(not(unix))]
        let used = || false;
        move_data(
            &root.join("com.danielkov.kernel"),
            &root.join(crate::IDENTIFIER),
            used,
        );
    }
}

#[cfg(desktop)]
fn move_data(old: &std::path::Path, new: &std::path::Path, used: impl Fn() -> bool) {
    let Ok(meta) = old.symlink_metadata() else {
        return;
    };
    if meta.is_symlink() {
        if std::fs::read_link(old).is_ok_and(|to| to == new) && !used() {
            let _ = std::fs::remove_file(old);
        }
    } else if new.symlink_metadata().is_err() {
        if let Err(error) = std::fs::rename(old, new) {
            eprintln!("Could not move {}: {error}", old.display());
            return;
        }
        // Session hosts from before the move still use the old path.
        #[cfg(unix)]
        if used() {
            let _ = std::os::unix::fs::symlink(new, old);
        }
    }
}

#[cfg(all(test, unix))]
mod data_tests {
    use super::move_data;
    use std::fs;

    #[test]
    fn old_hosts_keep_their_path_to_the_data() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old"), dir.path().join("new"));
        move_data(&old, &new, || true);
        assert!(!new.exists());
        fs::create_dir(&old).unwrap();
        fs::write(old.join("file"), "saved").unwrap();
        move_data(&old, &new, || true);
        assert!(!new.is_symlink());
        assert_eq!(fs::read(new.join("file")).unwrap(), b"saved");
        fs::write(old.join("late"), "from a host").unwrap();
        assert!(new.join("late").exists());
        move_data(&old, &new, || true);
        assert!(old.is_symlink());
        move_data(&old, &new, || false);
        assert!(old.symlink_metadata().is_err() && new.join("file").exists());
    }

    #[test]
    fn a_data_folder_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old"), dir.path().join("new"));
        fs::create_dir(&old).unwrap();
        fs::create_dir(&new).unwrap();
        fs::write(new.join("file"), "current").unwrap();
        move_data(&old, &new, || false);
        assert!(old.is_dir() && new.join("file").exists());
    }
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
/// The login shell knows, but its profile may take seconds, so it is asked in
/// the background. The environment is never changed: other threads read it.
#[cfg(desktop)]
mod shell_path {
    use std::{
        ffi::OsString,
        sync::{Arc, OnceLock, RwLock},
    };

    type Answer = Arc<OnceLock<Option<OsString>>>;
    // Unset in processes that inherit a complete PATH: session hosts and daemons.
    static PROBE: RwLock<Option<Answer>> = RwLock::new(None);

    fn current() -> Option<Answer> {
        PROBE.read().unwrap().clone()
    }

    /// The login shell's PATH, or the inherited one where no probe was started,
    /// it failed or it took too long. Waits for a probe that is still running.
    pub fn get() -> OsString {
        let shell = current().and_then(|probe| {
            if probe.get().is_none() {
                use tokio::runtime::{Handle, RuntimeFlavor::MultiThread};
                // Let the runtime move other tasks off this worker first.
                match Handle::try_current() {
                    Ok(h) if h.runtime_flavor() == MultiThread => {
                        tokio::task::block_in_place(|| probe.wait());
                    }
                    _ => {
                        probe.wait();
                    }
                }
            }
            probe.get()?.clone()
        });
        shell
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default()
    }

    /// Ask again, because an installer may have edited the shell profile since.
    /// Blocks this caller only; others use the previous answer until it changes.
    pub fn refresh() {
        #[cfg(unix)]
        if let Some(probe) = current() {
            if probe.get().is_none() {
                probe.wait();
            } else if let Some(path) = unix::ask_login_shell() {
                *PROBE.write().unwrap() = Some(Arc::new(OnceLock::from(Some(path))));
            }
        }
    }

    #[cfg(unix)]
    pub use unix::start;

    #[cfg(unix)]
    mod unix {
        use super::{Answer, OsString, PROBE};
        use std::{
            ffi::OsStr,
            io::{self, Read},
            os::unix::{ffi::OsStringExt, process::CommandExt},
            process::{Command, Stdio},
            sync::mpsc,
            time::Duration,
        };

        const MARK: &str = "__KERNEL_PATH__";

        pub fn start() {
            let probe = Answer::default();
            *PROBE.write().unwrap() = Some(probe.clone());
            let answer = probe.clone();
            let started = std::thread::Builder::new()
                .name("shell-path".into())
                .spawn(move || {
                    // Waiters must be released even if this thread panics.
                    let path = std::panic::catch_unwind(ask_login_shell);
                    let _ = answer.set(path.ok().flatten());
                });
            if started.is_err() {
                let _ = probe.set(None);
            }
        }

        pub(super) fn ask_login_shell() -> Option<OsString> {
            let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
            ask(&shell, Duration::from_secs(5))
        }

        /// Profiles may print banners; only the text between the markers is the PATH.
        pub(super) fn parse(output: &[u8]) -> Option<OsString> {
            let mark = MARK.as_bytes();
            let find = |bytes: &[u8]| bytes.windows(mark.len()).position(|w| w == mark);
            let rest = &output[find(output)? + mark.len()..];
            let path = &rest[..find(rest)?];
            (!path.is_empty()).then(|| OsString::from_vec(path.to_vec()))
        }

        pub(super) fn ask(shell: &OsStr, limit: Duration) -> Option<OsString> {
            let mut command = Command::new(shell);
            command
                .args(["-ilc", &format!("printf '{MARK}%s{MARK}' \"$PATH\"")])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            // Its own session: an interactive shell must not take over the
            // terminal Kernel was started from, and a hung one is killed whole.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = command.spawn().ok()?;
            let mut stdout = child.stdout.take()?;
            let (tx, rx) = mpsc::channel();
            // Stop at the closing marker, not at end of file: programs started
            // by the profile can keep the pipe open after the shell exits.
            std::thread::spawn(move || {
                let mut output = Vec::new();
                let mut chunk = [0; 4096];
                let path = loop {
                    match stdout.read(&mut chunk) {
                        Ok(n) if n > 0 => output.extend_from_slice(&chunk[..n]),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        _ => break None,
                    }
                    if let Some(path) = parse(&output) {
                        break Some(path);
                    }
                };
                let _ = tx.send(path);
            });
            let answer = rx.recv_timeout(limit);
            if answer.is_err() {
                // SAFETY: the unreaped child leads the process group it created.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            }
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            answer.ok().flatten()
        }
    }

    #[cfg(all(test, unix))]
    mod tests {
        use super::unix::{ask, parse};
        use std::time::{Duration, Instant};
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt, os::unix::fs::PermissionsExt};

        #[test]
        fn path_is_read_between_markers_only() {
            let m = "__KERNEL_PATH__";
            let ok = |s: String| parse(s.as_bytes());
            assert_eq!(
                ok(format!("Welcome!\n{m}/a b:/c{m}\nbye")).as_deref(),
                Some(OsStr::new("/a b:/c"))
            );
            assert_eq!(ok(format!("{m}{m}")), None);
            assert_eq!(ok(format!("{m}/partial")), None);
            assert_eq!(ok("no marker".into()), None);
            let raw = [m.as_bytes(), b"/caf\xe9", m.as_bytes()].concat();
            assert_eq!(parse(&raw).unwrap().as_bytes(), b"/caf\xe9");
        }

        fn shell(body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("shell");
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            (dir, path)
        }

        #[test]
        fn probe_survives_noisy_lingering_and_hanging_profiles() {
            // Over a pipe buffer of banner, then a background job holding stdout.
            let (_dir, noisy) =
                shell("yes banner | head -c 200000; sleep 3 & PATH=/probed:/bin; eval \"$2\"");
            let start = Instant::now();
            assert_eq!(
                ask(noisy.as_os_str(), Duration::from_secs(20)).as_deref(),
                Some(OsStr::new("/probed:/bin"))
            );
            assert!(start.elapsed() < Duration::from_secs(3));

            let (_dir, hung) = shell("sleep 30");
            let start = Instant::now();
            assert_eq!(ask(hung.as_os_str(), Duration::from_millis(200)), None);
            assert!(start.elapsed() < Duration::from_secs(5));
            assert_eq!(ask(OsStr::new("/missing"), Duration::from_secs(1)), None);
        }
    }
}
#[cfg(all(desktop, unix))]
pub(crate) use shell_path::start as probe_shell_path;
#[cfg(desktop)]
pub(crate) use shell_path::{get as inherited_path, refresh as refresh_path};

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
