//! Read-only, bounded previews. Review never applies a patch or updates a checkout.
use serde_json::{json, Value};
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

const STATUS_LIMIT: usize = 32 * 1024;
const PATCH_LIMIT: usize = 128 * 1024;

fn git(root: &Path, args: &[&str], limit: usize) -> Result<(String, bool), String> {
    let mut child = Command::new("git")
        .current_dir(root)
        .env_clear()
        .env("PATH", crate::discovery::search_path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // Git diagnostics can include remote URLs and credentials.
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Couldn't start Git on the session machine.")?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes);
    let truncated = bytes.len() > limit;
    if truncated || read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if read.is_err() || (!truncated && !status.success()) {
        return Err("Git couldn't compare this checkout with its starting revision.".into());
    }
    bytes.truncate(limit);
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

pub(super) fn review(root: &Path, base: Option<&str>) -> Result<Value, String> {
    if !root.is_dir() {
        return Err("The session folder is unavailable.".into());
    }
    if !root.join(".git").try_exists().map_err(|e| e.to_string())? {
        return Ok(json!({"git":false}));
    }
    if let Some(id) = base {
        if !matches!(id.len(), 40 | 64) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid starting revision.".into());
        }
    }
    // NUL-separated records preserve spaces, tabs and newlines in paths.
    let worktrees = git(
        root,
        &["worktree", "list", "--porcelain", "-z"],
        STATUS_LIMIT,
    )
    .ok()
    .filter(|(_, truncated)| !truncated)
    .map(|(listing, _)| {
        listing
            .split('\0')
            .filter_map(|field| field.strip_prefix("worktree "))
            .filter(|path| Path::new(path).is_dir())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    let (status, status_truncated) = git(
        root,
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignore-submodules=all",
            "--",
            ".",
        ],
        STATUS_LIMIT,
    )?;
    // List untracked paths, never follow or open them. Git's diff includes
    // committed, staged and unstaged tracked changes against the same tree.
    let (patch, patch_truncated) = git(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            base.unwrap_or("HEAD"),
            "--",
            ".",
        ],
        PATCH_LIMIT,
    )?;
    Ok(json!({
        "git":true, "worktrees":worktrees, "base":base, "status":status, "patch":patch,
        "truncated": status_truncated || patch_truncated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn compares_to_start_including_commits_and_bounds_large_previews() {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fixture.path();
        assert_eq!(review(dir, None).unwrap()["git"], false);
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        };
        run(&["init", "-q"]);
        fs::write(dir.join("tracked"), "start\n").unwrap();
        run(&["add", "tracked"]);
        run(&["commit", "-qm", "initial"]);
        let base = run(&["rev-parse", "HEAD"]);
        fs::write(dir.join("tracked"), "committed\n").unwrap();
        run(&["commit", "-qam", "changed"]);
        fs::write(dir.join("new file"), "not for preview").unwrap();
        let result = review(dir, Some(base.trim())).unwrap();
        assert!(result["patch"].as_str().unwrap().contains("+committed"));
        assert!(result["status"].as_str().unwrap().contains("new file"));
        assert!(!result.to_string().contains("not for preview"));
        assert!(review(dir, Some("--stat")).is_err());
        fs::write(dir.join("tracked"), "x".repeat(PATCH_LIMIT + 1)).unwrap();
        let result = review(dir, None).unwrap();
        assert_eq!(result["truncated"], true);
        assert_eq!(result["patch"].as_str().unwrap().len(), PATCH_LIMIT);
    }
}
