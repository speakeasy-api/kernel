use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Preserve the user's PATH order. GUI launches may lack paths to package
/// managers and standalone CLI installs, even after startup's login-shell probe.
/// The probe runs in the background; the first caller may wait for its answer.
/// Child processes need this explicitly: Kernel's own environment is unchanged.
/// Never resolve a harness relative to a workspace.
pub(crate) fn search_path() -> OsString {
    let mut dirs = Vec::new();
    let mut add = |dir: PathBuf| {
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    let inherited = crate::startup::inherited_path();
    for dir in env::split_paths(&inherited) {
        add(dir);
    }
    for var in ["PNPM_HOME", "NVM_BIN"] {
        if let Some(dir) = env::var_os(var) {
            add(dir.into());
        }
    }
    if let Some(home) = env::home_dir() {
        for path in [
            ".local/bin",
            ".cargo/bin",
            ".opencode/bin",
            ".bun/bin",
            ".volta/bin",
            ".npm-global/bin",
            ".local/share/pnpm",
            ".asdf/shims",
            ".local/share/mise/shims",
        ] {
            add(home.join(path));
        }
        #[cfg(target_os = "macos")]
        add(home.join("Library/pnpm"));
        #[cfg(windows)]
        add(home.join("scoop/shims"));
    }
    #[cfg(unix)]
    for path in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
        "/opt/local/bin",
        "/snap/bin",
    ] {
        add(path.into());
    }
    #[cfg(windows)]
    for (var, path) in [
        ("APPDATA", "npm"),
        ("LOCALAPPDATA", "pnpm"),
        ("ProgramFiles", "nodejs"),
    ] {
        if let Some(base) = env::var_os(var) {
            add(PathBuf::from(base).join(path));
        }
    }
    env::join_paths(dirs).unwrap_or(inherited)
}

fn executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: path is NUL-terminated and lives for the duration of access.
        unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    true
}

fn resolve(dirs: &[PathBuf], name: &str) -> Option<String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    #[cfg(windows)]
    let suffixes = [".com", ".exe", ".bat", ".cmd"];
    #[cfg(not(windows))]
    let suffixes = [""];
    for dir in dirs {
        for suffix in suffixes {
            let path = dir.join(format!("{name}{suffix}"));
            if executable(&path) {
                // Preserve symlink names: some shims dispatch on argv[0].
                if let Some(path) = path.to_str() {
                    return Some(path.to_owned());
                }
            }
        }
    }
    None
}

/// Keep the harness's own directory reachable. A detached host can predate the
/// install, and npm shims need the `node` that sits beside them.
pub(crate) fn path_for(executable: &str) -> OsString {
    let path = search_path();
    let Some(dir) = Path::new(executable).parent().filter(|d| d.is_absolute()) else {
        return path;
    };
    let mut dirs: Vec<_> = env::split_paths(&path).collect();
    if !dirs.iter().any(|d| d == dir) {
        dirs.push(dir.into());
    }
    env::join_paths(dirs).unwrap_or(path)
}

/// Prefer the same Claude CLI the picker discovered over the adapter's bundled CLI.
pub(crate) fn claude_for_adapter(adapter: &str, path: &std::ffi::OsStr) -> Option<String> {
    if Path::new(adapter).file_stem()? != "claude-agent-acp" {
        return None;
    }
    let dirs: Vec<_> = env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .collect();
    resolve(&dirs, "claude")
}

/// Only inspect files; refreshing the picker never runs any of the candidates.
/// `refresh` also asks the login shell again, for a PATH an installer changed.
pub async fn discover_harnesses(
    names: Vec<String>,
    refresh: bool,
) -> Result<HashMap<String, String>, String> {
    tokio::task::spawn_blocking(move || {
        if refresh {
            crate::startup::refresh_path();
        }
        let dirs: Vec<_> = env::split_paths(&search_path())
            .filter(|dir| dir.is_absolute() && dir.is_dir())
            .collect();
        names
            .into_iter()
            .filter_map(|name| resolve(&dirs, &name).map(|path| (name, path)))
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accepts_command_names() {
        let binary = env::current_exe().unwrap();
        let dirs = [binary.parent().unwrap().to_owned()];
        assert_eq!(resolve(&dirs, binary.to_str().unwrap()), None);
        assert_eq!(resolve(&dirs, "../kit"), None);
        assert_eq!(resolve(&dirs, "not-a-real-harness"), None);
    }

    #[cfg(unix)]
    #[test]
    fn harness_directory_is_the_last_resort_on_its_path() {
        assert_eq!(path_for("kit"), search_path());
        assert_eq!(path_for("/bin/kit"), search_path());
        let added = path_for("/new/node/bin/codex-acp");
        let dirs: Vec<_> = env::split_paths(&added).collect();
        assert_eq!(dirs.last().unwrap(), Path::new("/new/node/bin"));
        assert_eq!(dirs.len(), env::split_paths(&search_path()).count() + 1);
    }

    #[cfg(unix)]
    #[test]
    fn only_claude_adapter_gets_local_cli_when_available() {
        let dir = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.as_os_str();
        assert_eq!(claude_for_adapter("claude-agent-acp", path), None);
        let cli = dir.join("claude");
        std::os::unix::fs::symlink(env::current_exe().unwrap(), &cli).unwrap();
        assert_eq!(claude_for_adapter("codex-acp", path), None);
        assert_eq!(
            claude_for_adapter("/bin/claude-agent-acp", path).as_deref(),
            cli.to_str()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn skips_non_executables_and_keeps_first_shim() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dirs = [root.join("one"), root.join("two"), root.join("three")];
        for dir in &dirs {
            std::fs::create_dir_all(dir).unwrap();
        }
        let file = dirs[0].join("codex-acp");
        std::fs::write(&file, "not executable").unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644)).unwrap();
        for dir in &dirs[1..] {
            symlink(env::current_exe().unwrap(), dir.join("codex-acp")).unwrap();
        }
        assert_eq!(
            resolve(&dirs, "codex-acp").as_deref(),
            dirs[1].join("codex-acp").to_str()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
