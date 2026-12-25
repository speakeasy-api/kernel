#![cfg(all(desktop, unix, debug_assertions))]
//! A Dock launch gets a bare PATH. The login shell's PATH must reach harness
//! discovery and every child process without changing Kernel's environment.

use kernel_core::Service;
use serde_json::json;
use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Instant};

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn slow_login_shell_path_reaches_discovery_and_children() {
    if let Ok(bin) = env::var("SHELL_PATH_PROBED") {
        let start = Instant::now();
        assert!(!kernel_core::bootstrap());
        assert!(
            start.elapsed().as_millis() < 500,
            "startup waited {:?} for the shell",
            start.elapsed()
        );
        let kit = Path::new(&bin).join("kit").to_str().unwrap().to_owned();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let service = Service::new(|_, _| {});
            // Both calls arrive while the shell is still running its profile.
            let (found, path) = tokio::join!(
                service.call("", "discover_harnesses", json!({"names":["kit"]})),
                service.call("", "kit_cli", json!({"executable":kit,"args":["usage"]})),
            );
            assert_eq!(found.unwrap(), json!({"kit":kit}));
            let path = path.unwrap();
            assert!(
                path.as_str()
                    .unwrap()
                    .starts_with(&format!("{bin}:/usr/bin"))
            );
            // An installer adds a folder to the profile. Only a recheck asks again.
            let new = Path::new(&bin).with_file_name("new");
            fs::create_dir(&new).unwrap();
            script(&new.join("kernel-test-harness"), "");
            fs::write(
                new.with_file_name("profile"),
                format!("PATH={}:$PATH", new.display()),
            )
            .unwrap();
            let find = |refresh| {
                let args = json!({"names":["kernel-test-harness"], "refresh":refresh});
                service.call("", "discover_harnesses", args)
            };
            assert_eq!(find(false).await.unwrap(), json!({}));
            let codex = new.join("kernel-test-harness");
            let installed = json!({"kernel-test-harness":codex.to_str().unwrap()});
            assert_eq!(find(true).await.unwrap(), installed);
            assert_eq!(find(false).await.unwrap(), installed);
            service.shutdown().await;
        });
        assert_eq!(env::var("PATH").unwrap(), "/usr/bin:/bin");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    script(&bin.join("kit"), "printf %s \"$PATH\"");
    let shell = root.join("shell");
    script(
        &shell,
        &format!(
            "sleep 1\necho Welcome\nPATH={0}:$PATH\n[ -f {1} ] && . {1}\neval \"$2\"",
            bin.display(),
            root.join("profile").display()
        ),
    );
    let status = Command::new(env::current_exe().unwrap())
        .args([
            "slow_login_shell_path_reaches_discovery_and_children",
            "--exact",
            "--nocapture",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &root)
        .env("SHELL", &shell)
        // Keeps the service away from the keychain and the shared session host.
        .env("KERNEL_TEST_SESSION_DIR", root.join("keeper"))
        .env("SHELL_PATH_PROBED", &bin)
        .status()
        .unwrap();
    assert!(status.success());
}
