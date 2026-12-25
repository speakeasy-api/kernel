//! Read-only, bounded previews. Review never applies a patch or updates a checkout.
use serde_json::{json, Value};
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

const STATUS_LIMIT: usize = 256 * 1024;
const PATCH_LIMIT: usize = 1024 * 1024;

/// Git, unable to run anything the repository configures or to write to it.
/// Untracked files are listed by path and never opened.
struct Git<'a> {
    root: &'a Path,
    overrides: Vec<String>,
}

impl<'a> Git<'a> {
    fn new(root: &'a Path) -> Result<Self, String> {
        let mut git = Self {
            root,
            overrides: [
                "core.fsmonitor=false",
                "core.hooksPath=/dev/null",
                // `git diff` rewrites the index to refresh it, even without
                // optional locks. Files that were only touched then appear as a
                // header without changes, which viewers leave out.
                "diff.autoRefreshIndex=false",
            ]
            .map(str::to_owned)
            .into(),
        };
        // Git runs clean filters on changed files to compare them. No option
        // turns filters off, so each configured one is replaced by nothing. Git
        // itself lists them, so included and per-worktree files count too.
        let names = ["config", "--name-only", "-z", "--get-regexp", r"^filter\."];
        let (names, truncated, code) = git.output(&names, STATUS_LIMIT)?;
        // One means that there are none. Anything else leaves them unknown.
        if !truncated && !matches!(code, Some(0 | 1)) {
            return Err("Git couldn’t read this repository’s configuration.".into());
        }
        let mut filters: Vec<_> = names
            .split_terminator('\0')
            .filter_map(|name| name.rsplit_once('.').map(|(filter, _)| filter))
            .collect();
        filters.sort_unstable();
        filters.dedup();
        // `-c` ends a name at the first equals sign.
        if truncated || filters.iter().any(|name| name.contains('=')) {
            return Err("Kernel can’t safely turn off this repository’s Git filters, so it doesn’t show its changes.".into());
        }
        for name in filters {
            for setting in ["clean=", "process=", "required=false"] {
                git.overrides.push(format!("{name}.{setting}"));
            }
        }
        Ok(git)
    }

    fn run(&self, args: &[&str], limit: usize) -> Result<(String, bool), String> {
        let (text, truncated, code) = self.output(args, limit)?;
        if !truncated && code != Some(0) {
            return Err("Git couldn't compare this checkout with its starting revision.".into());
        }
        Ok((text, truncated))
    }

    /// What Git printed, whether it was cut, and the exit code.
    fn output(&self, args: &[&str], limit: usize) -> Result<(String, bool, Option<i32>), String> {
        let mut child = Command::new("git")
            .current_dir(self.root)
            .env_clear()
            // Git refuses a configuration with paths like ~/x without a home.
            .envs(std::env::home_dir().map(|home| ("HOME", home)))
            .env("PATH", crate::discovery::search_path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            // Older versions of Git fetch missing objects anyway. Allow no transport.
            .env("GIT_ALLOW_PROTOCOL", "none")
            .arg("--no-optional-locks")
            .args(self.overrides.iter().flat_map(|value| ["-c", value]))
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
        read.map_err(|e| e.to_string())?;
        bytes.truncate(limit);
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Ok((text, truncated, status.code()))
    }

    fn line(&self, args: &[&str]) -> Result<String, String> {
        let (text, _) = self.run(args, STATUS_LIMIT)?;
        Ok(text.trim_end_matches(['\r', '\n']).to_owned())
    }
}

/// The records of `status -z`, and the untracked paths relative to `prefix`.
fn status_lines(records: &str, truncated: bool, prefix: &str) -> (String, Vec<String>) {
    let mut fields: Vec<_> = records.split('\0').collect();
    // What follows the last separator is empty, or a path that was cut short.
    debug_assert!(truncated || fields.last() == Some(&""));
    fields.pop();
    let mut fields = fields.into_iter();
    let (mut lines, mut untracked) = (Vec::new(), Vec::new());
    while let Some(field) = fields.next() {
        let Some((state, path)) = field.split_at_checked(3) else {
            continue;
        };
        if state == "?? " {
            untracked.push(path.strip_prefix(prefix).unwrap_or(path).to_owned());
        }
        if state.starts_with(['R', 'C']) {
            let from = fields.next().unwrap_or_default();
            lines.push(format!("{state}{from} -> {path}"));
        } else {
            lines.push(field.to_owned());
        }
    }
    (lines.join("\n"), untracked)
}

pub(super) fn review(root: &Path, base: Option<&str>) -> Result<Value, String> {
    if !root.is_dir() {
        return Err("The session folder is unavailable.".into());
    }
    // A session can start in a folder inside a checkout.
    if !root.ancestors().any(|dir| dir.join(".git").exists()) {
        return Ok(json!({"git":false}));
    }
    if let Some(id) = base {
        if !matches!(id.len(), 40 | 64) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid starting revision.".into());
        }
    }
    let git = Git::new(root)?;
    // NUL-separated records preserve spaces, tabs and newlines in paths.
    let worktrees = git
        .run(&["worktree", "list", "--porcelain", "-z"], STATUS_LIMIT)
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
    let prefix = git.line(&["rev-parse", "--show-prefix"])?;
    let (records, status_truncated) = git.run(
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=all",
            "--",
            ".",
        ],
        STATUS_LIMIT,
    )?;
    let (status, untracked) = status_lines(&records, status_truncated, &prefix);
    // Before the first commit, everything added so far is new.
    let unborn = git
        .line(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .is_err();
    let against = match base {
        Some(base) => base.to_owned(),
        None if unborn => git.line(&["hash-object", "-t", "tree", "--stdin"])?,
        None => "HEAD".to_owned(),
    };
    // Git's diff includes committed, staged and unstaged tracked changes
    // against the same tree. Settings of the repository can't change its form.
    let diff = |form: &[&str], limit| {
        let mut args = vec!["diff"];
        args.extend(form);
        args.extend([
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-relative",
            "--find-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--ignore-submodules=all",
            &against,
            "--",
            ".",
        ]);
        git.run(&args, limit)
    };
    let (patch, patch_truncated) = diff(&["--patch"], PATCH_LIMIT)?;
    // "12 files changed, 3 insertions(+)". Says what a cut preview leaves out.
    let files = patch_truncated
        .then(|| diff(&["--shortstat"], STATUS_LIMIT).ok())
        .flatten()
        .and_then(|(line, _)| line.split_whitespace().next()?.parse::<usize>().ok());
    Ok(json!({
        "git":true, "worktrees":worktrees, "base":base, "unborn":unborn && base.is_none(),
        "status":status, "untracked":untracked, "patch":patch, "files":files,
        "truncated": status_truncated || patch_truncated,
        "untrackedTruncated": status_truncated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    fn repository() -> (tempfile::TempDir, PathBuf) {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fixture.path().canonicalize().unwrap();
        run(&dir, &["init", "-q"]);
        (fixture, dir)
    }

    fn run(dir: &Path, args: &[&str]) -> String {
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
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn text<'a>(result: &'a Value, key: &str) -> &'a str {
        result[key].as_str().unwrap()
    }

    #[test]
    fn compares_to_start_including_commits_and_bounds_large_previews() {
        let (_fixture, dir) = repository();
        fs::write(dir.join("tracked"), "start\n").unwrap();
        run(&dir, &["add", "tracked"]);
        run(&dir, &["commit", "-qm", "initial"]);
        let base = run(&dir, &["rev-parse", "HEAD"]);
        fs::write(dir.join("tracked"), "committed\n").unwrap();
        run(&dir, &["commit", "-qam", "changed"]);
        fs::write(dir.join("new file"), "not for preview").unwrap();
        let result = review(&dir, Some(base.trim())).unwrap();
        assert!(text(&result, "patch").contains("+committed"));
        assert_eq!(result["untracked"], json!(["new file"]));
        assert_eq!(result["status"], "?? new file");
        assert_eq!(result["files"], Value::Null);
        assert!(!result.to_string().contains("not for preview"));
        assert!(review(&dir, Some("--stat")).is_err());
        assert_eq!(review(&dir, None).unwrap()["patch"], "");
        fs::write(dir.join("tracked"), "x".repeat(PATCH_LIMIT + 1)).unwrap();
        let result = review(&dir, None).unwrap();
        assert_eq!(result["truncated"], true);
        assert_eq!(result["files"], 1);
        assert_eq!(text(&result, "patch").len(), PATCH_LIMIT);
    }

    #[test]
    fn plain_folders_new_repositories_and_subfolders_can_be_reviewed() {
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(review(plain.path(), None).unwrap()["git"], false);
        assert!(review(&plain.path().join("gone"), None).is_err());

        let (_fixture, dir) = repository();
        let inner = dir.join("inner");
        fs::create_dir(&inner).unwrap();
        fs::write(inner.join("first"), "one\n").unwrap();
        fs::write(dir.join("outside"), "two\n").unwrap();
        run(&dir, &["add", "."]);
        let result = review(&dir, None).unwrap();
        assert_eq!(result["unborn"], true);
        assert!(text(&result, "patch").contains("+one"));
        run(&dir, &["commit", "-qm", "initial"]);

        run(&dir, &["mv", "inner/first", "inner/moved é"]);
        fs::write(inner.join("binary"), b"\0\x01").unwrap();
        run(&dir, &["add", "inner/binary"]);
        fs::write(inner.join("loose"), "").unwrap();
        fs::write(dir.join("outside"), "changed\n").unwrap();
        let result = review(&inner, None).unwrap();
        assert_eq!(result["unborn"], false);
        assert_eq!(result["untracked"], json!(["loose"]));
        let patch = text(&result, "patch");
        assert!(patch.contains("rename from inner/first"), "{patch}");
        assert!(patch.contains("Binary files /dev/null and b/inner/binary differ"));
        assert!(!patch.contains("outside"));
        assert!(text(&result, "status").contains("R  inner/first -> inner/moved é"));
    }

    #[test]
    fn unknown_filters_are_never_ignored() {
        let (_fixture, dir) = repository();
        run(&dir, &["config", "filter.a=b.clean", "cat"]);
        assert!(review(&dir, None).unwrap_err().contains("filters"));
        fs::write(dir.join(".git/config"), "[broken").unwrap();
        assert!(review(&dir, None).is_err());
    }

    #[test]
    fn status_records_survive_odd_paths_and_truncation() {
        let records = " M in/a b\0R  in/new\0in/old\0?? in/line\nbreak\0?? in/cu";
        let (lines, untracked) = status_lines(records, true, "in/");
        assert_eq!(lines, " M in/a b\nR  in/old -> in/new\n?? in/line\nbreak");
        assert_eq!(untracked, ["line\nbreak"]);
        assert_eq!(status_lines("", false, ""), (String::new(), vec![]));
    }

    #[cfg(unix)]
    #[test]
    fn reading_runs_nothing_from_the_repository_and_writes_nothing() {
        const FILES: [&str; 6] = [
            "filtered",
            "processed",
            "converted",
            "included",
            "specific",
            "elsewhere",
        ];
        let (_fixture, dir) = repository();
        let ran = dir.join("ran");
        fs::write(
            dir.join(".gitattributes"),
            "filtered filter=evil\nprocessed filter=evil.two\nconverted diff=evil\n\
             included filter=Included\nspecific filter=worktree\n",
        )
        .unwrap();
        fs::write(dir.join(".git/info/exclude"), "ran\nextra-*\n").unwrap();
        for name in FILES.into_iter().chain(["touched"]) {
            fs::write(dir.join(name), "before\n").unwrap();
        }
        // A submodule has settings of its own.
        let (_library, library) = repository();
        fs::write(library.join(".gitattributes"), "code filter=inner\n").unwrap();
        fs::write(library.join("code"), "before\n").unwrap();
        run(&library, &["add", "."]);
        run(&library, &["commit", "-qm", "initial"]);
        let source = library.display().to_string();
        let allow = "protocol.file.allow=always";
        run(
            &dir,
            &["-c", allow, "submodule", "add", "-q", &source, "module"],
        );
        run(&dir, &["add", "."]);
        run(&dir, &["commit", "-qm", "initial"]);
        let program = |name: &str| format!("sh -c 'echo {name} >> \"{}\"; cat'", ran.display());
        for key in [
            "filter.evil.clean",
            "filter.evil.two.process",
            "diff.external",
            "diff.evil.textconv",
            "diff.evil.command",
            "core.fsmonitor",
            "core.pager",
            "core.sshCommand",
        ] {
            run(&dir, &["config", key, &program(key)]);
        }
        run(&dir, &["config", "filter.evil.required", "true"]);
        run(&dir, &["config", "filter.evil.two.required", "true"]);
        run(&dir, &["config", "color.diff", "always"]);
        run(&dir, &["config", "diff.noprefix", "true"]);
        // Settings that live outside the repository's own file.
        fs::write(dir.join("extra-attributes"), "elsewhere filter=elsewhere\n").unwrap();
        let attributes = dir.join("extra-attributes").display().to_string();
        run(&dir, &["config", "core.attributesFile", &attributes]);
        run(
            &dir,
            &["config", "filter.elsewhere.clean", &program("elsewhere")],
        );
        run(&dir, &["config", "include.path", "~/does-not-exist"]);
        let extra = dir.join("extra-config").display().to_string();
        for (key, name) in [
            ("filter.Included.clean", "included"),
            ("core.fsmonitor", "included fsmonitor"),
        ] {
            run(&dir, &["config", "--file", &extra, key, &program(name)]);
        }
        run(&dir, &["config", "--add", "include.path", &extra]);
        run(&dir, &["config", "extensions.worktreeConfig", "true"]);
        let own = program("worktree");
        run(
            &dir,
            &["config", "--worktree", "filter.worktree.clean", &own],
        );
        let module = dir.join("module");
        for key in ["filter.inner.clean", "core.fsmonitor", "diff.external"] {
            run(&module, &["config", key, &program("submodule")]);
        }
        fs::write(module.join("code"), "after\n").unwrap();
        let hook = dir.join(".git/hooks/post-index-change");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(
            &hook,
            format!("#!/bin/sh\necho hook >> '{}'\n", ran.display()),
        )
        .unwrap();
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        for name in FILES {
            fs::write(dir.join(name), "after\n").unwrap();
        }
        // Only its time differs, which tempts Git into refreshing the index.
        let touched = fs::File::options()
            .write(true)
            .open(dir.join("touched"))
            .unwrap();
        touched
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        let snapshot = || {
            let mut files = Vec::new();
            let mut folders = vec![dir.join(".git")];
            while let Some(folder) = folders.pop() {
                for entry in fs::read_dir(folder).unwrap() {
                    let entry = entry.unwrap();
                    let meta = entry.metadata().unwrap();
                    if meta.is_dir() {
                        folders.push(entry.path());
                    } else {
                        let time = (meta.mtime(), meta.mtime_nsec());
                        files.push((entry.path(), meta.ino(), meta.len(), time));
                    }
                }
            }
            files.sort();
            files
        };
        let before = snapshot();
        // Setting up may have run some of these. Only the review counts.
        let _ = fs::remove_file(&ran);
        let result = review(&dir, None).unwrap();
        assert!(!ran.exists(), "{}", fs::read_to_string(&ran).unwrap());
        assert_eq!(before, snapshot());
        let patch = text(&result, "patch");
        for name in FILES {
            assert!(patch.contains(&format!("+++ b/{name}\n")), "{patch}");
        }
        assert_eq!(patch.matches("+after\n").count(), FILES.len());
    }
}
