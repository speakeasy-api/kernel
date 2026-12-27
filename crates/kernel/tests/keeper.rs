#![cfg(all(desktop, unix, debug_assertions))]

use kernel_core::Service;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

struct Host(Child);

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn isolated(program: &Path, root: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(root)
        .stdin(Stdio::null())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_DATA_HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("XDG_RUNTIME_DIR", root)
        .env("KERNEL_TEST_SESSION_DIR", root.join("keeper"));
    command
}

#[test]
fn active_turn_survives_client_restart() {
    if let Ok(phase) = env::var("KEEPER_CLIENT_PHASE") {
        #[cfg(target_os = "macos")]
        if phase == "force" {
            env::set_current_dir(env::var_os("HOME").unwrap()).unwrap();
        }
        let root = env::current_dir().unwrap();
        assert_eq!(env::var_os("HOME").unwrap(), root.as_os_str());
        assert_eq!(
            env::var_os("KERNEL_TEST_SESSION_DIR").unwrap(),
            root.join("keeper").as_os_str()
        );
        assert!(root.join("keeper").is_dir());
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            tokio::time::timeout(Duration::from_secs(15), client(&phase))
                .await
                .expect("client stalled");
        });
        return;
    }

    let temp = tempfile::Builder::new()
        .prefix("kernel-test-")
        .tempdir_in("/tmp")
        .unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("fixture.sh"), include_str!("fixtures/keeper.sh")).unwrap();
    let mut host = Host(
        isolated(Path::new(env!("CARGO_BIN_EXE_kernel")), &root)
            .arg("--session-host")
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    loop {
        assert_eq!(host.0.try_wait().unwrap(), None, "host exited");
        if let Ok(entries) = fs::read_dir(root.join("keeper")) {
            if entries.flatten().any(|e| {
                e.path().extension().is_some_and(|x| x == "sock")
                    && UnixStream::connect(e.path()).is_ok()
            }) {
                break;
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no private keeper socket"
        );
        thread::sleep(Duration::from_millis(10));
    }

    // Each viewer gets a fresh process, including its own runtime and globals.
    for phase in ["start", "resume"] {
        let status = isolated(&env::current_exe().unwrap(), &root)
            .args([
                "--exact",
                "active_turn_survives_client_restart",
                "--nocapture",
            ])
            .env("KEEPER_CLIENT_PHASE", phase)
            .status()
            .unwrap();
        assert!(status.success(), "{phase} failed");
        assert_eq!(host.0.try_wait().unwrap(), None);
        assert_eq!(
            fs::read_to_string(root.join("launches"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
    let requests: Vec<Value> = fs::read_to_string(root.join("requests"))
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0]["method"], "initialize");
    assert_eq!(requests[1]["method"], "session/new");
    assert_eq!(requests[2]["method"], "session/prompt");
    assert_eq!(requests[3]["id"], "ask");
    assert_eq!(
        requests[3]["result"]["outcome"],
        json!({"outcome":"selected","optionId":"once"})
    );
    assert_eq!(requests[4]["method"], "session/cancel");
    assert_eq!(requests[4]["params"]["sessionId"], "live");
}

async fn client(phase: &str) {
    let (tx, mut events) = mpsc::unbounded_channel();
    let service = Service::new(move |name, batch| {
        if name == "acp-events" {
            for event in batch.as_array().unwrap() {
                let _ = tx.send(event.clone());
            }
        }
    });
    if phase == "start" || phase == "force" {
        let launch = json!({"connectionId":"A", "attach":"new", "cwd":env::current_dir().unwrap(),
            "executable":"/bin/sh", "args":["fixture.sh"], "additionalDirectories":[]});
        let wire = service.call("", "acp_connect", launch).await.unwrap();
        assert_eq!(wire["sessionId"], "live");
        let prompt = json!({"connectionId":"A", "method":"session/prompt", "params":{
            "sessionId":"live", "prompt":[{"type":"text","text":"Edit"}]}});
        tokio::select! {
            result = service.call("", "acp_request", prompt) => panic!("prompt completed early: {result:?}"),
            request = next_event(&mut events, "A", |event| event["kind"] == "permission") => {
                fs::write("pending", request["data"]["requestId"].as_str().unwrap()).unwrap();
                if phase == "force" {
                    fs::write("viewer", std::process::id().to_string()).unwrap();
                    std::future::pending::<()>().await;
                }
            }
        }
    } else {
        let live = service.call("", "acp_running", json!({})).await.unwrap();
        assert_eq!(live.as_array().unwrap().len(), 1);
        let mut resume = live[0].clone();
        assert_eq!(resume["sessionId"], "live");
        resume["connectionId"] = json!("B");
        resume["attach"] = json!("resume");
        resume["reattachOnly"] = json!(true);
        let mut missing = resume.clone();
        missing["sessionId"] = json!("stale");
        assert_eq!(
            service.call("", "acp_connect", missing).await.unwrap_err(),
            "Session is no longer running"
        );
        let wire = service
            .call("", "acp_connect", resume.clone())
            .await
            .unwrap();
        assert_eq!(wire["connectionId"], "B");
        let replay = wire["meshReplay"].as_array().unwrap();
        assert!(replay.iter().all(|e| e["connectionId"] == "B"));
        // Other events, such as the approval policy snapshot, may interleave.
        let mut transcript = replay
            .iter()
            .filter(|e| e["kind"] == "update" || e["kind"] == "permission");
        assert_eq!(
            transcript.next().unwrap()["data"]["update"]["state"],
            "running"
        );
        assert_eq!(
            transcript.next().unwrap()["data"]["update"]["content"]["text"],
            "before restart"
        );
        let permission = transcript.next().unwrap();
        assert_eq!(permission["kind"], "permission");
        assert!(transcript.next().is_none());
        let request = &permission["data"]["requestId"];
        assert_eq!(request, &json!(fs::read_to_string("pending").unwrap()));
        service
            .call(
                "",
                "acp_permission",
                json!({"connectionId":"B","requestId":request,"optionId":"once"}),
            )
            .await
            .unwrap();
        next_event(&mut events, "B", |e| {
            e["data"]["update"]["content"]["text"] == "after approval"
        })
        .await;
        service
            .call(
                "",
                "acp_cancel",
                json!({"connectionId":"B","sessionId":"live"}),
            )
            .await
            .unwrap();
        next_event(&mut events, "B", |e| e["data"]["update"]["state"] == "idle").await;
        service
            .call("", "acp_disconnect", json!({"connectionId":"B"}))
            .await
            .unwrap();
        assert_eq!(
            service.call("", "acp_connect", resume).await.unwrap_err(),
            "Session is no longer running"
        );
        assert_eq!(
            service.call("", "acp_running", json!({})).await.unwrap(),
            json!([])
        );
    }
    service.shutdown().await;
}

async fn next_event(
    events: &mut mpsc::UnboundedReceiver<Value>,
    alias: &str,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    loop {
        let event = events.recv().await.unwrap();
        assert_eq!(event["connectionId"], alias);
        assert_ne!(event["kind"], "exit", "{event}");
        if matches(&event) {
            return event;
        }
    }
}

/// Run with `cargo test -p kernel --test keeper force_quit -- --ignored`
/// in a logged-in macOS desktop. Only the private fixture app is terminated.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a macOS GUI login and launches a temporary app"]
fn force_quit_preserves_active_turn() {
    let temp = tempfile::Builder::new()
        .prefix("kernel-force-")
        .tempdir_in("/tmp")
        .unwrap();
    let root = temp.path().canonicalize().unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    let app = root.join("Viewer.app");
    fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    fs::create_dir(root.join("keeper")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(root.join("keeper"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("fixture.sh"), include_str!("fixtures/keeper.sh")).unwrap();
    fs::copy(
        env::current_exe().unwrap(),
        app.join("Contents/MacOS/viewer"),
    )
    .unwrap();
    fs::write(
        app.join("Contents/Info.plist"),
        format!(
            r#"<plist version="1.0"><dict>
        <key>CFBundleIdentifier</key><string>com.inlucent.{name}</string>
        <key>CFBundleExecutable</key><string>viewer</string>
        <key>CFBundlePackageType</key><string>APPL</string>
    </dict></plist>"#
        ),
    )
    .unwrap();
    struct Job(String);
    impl Drop for Job {
        fn drop(&mut self) {
            let _ = Command::new("/bin/launchctl")
                .args(["bootout", &self.0])
                .output();
        }
    }
    let job_guard = Job(format!(
        "gui/{}/com.inlucent.kernel.test-host.{name}",
        unsafe { libc::geteuid() }
    ));
    let output = root.join("output");
    assert!(
        Command::new("/usr/bin/open")
            .args(["-ng"])
            .arg(&app)
            .arg("--stderr")
            .arg(&output)
            .args([
                "--env",
                "KEEPER_CLIENT_PHASE=force",
                "--env",
                &format!("HOME={}", root.display()),
                "--env",
                &format!("KERNEL_TEST_SESSION_DIR={}/keeper", root.display()),
                "--env",
                concat!("KERNEL_TEST_HOST_BINARY=", env!("CARGO_BIN_EXE_kernel")),
                "--args",
                "--exact",
                "active_turn_survives_client_restart",
                "--nocapture"
            ])
            .status()
            .unwrap()
            .success()
    );
    let start = Instant::now();
    while !root.join("viewer").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "viewer failed: {:?}",
            fs::read_to_string(&output)
        );
        thread::sleep(Duration::from_millis(50));
    }
    // Confirm this is an independent job, rather than merely a new process group.
    let job = Command::new("/bin/launchctl")
        .args(["print", &job_guard.0])
        .output()
        .unwrap();
    assert!(job.status.success());
    assert!(String::from_utf8_lossy(&job.stdout).contains("state = running"));
    let diagnostics =
        root.join("Library/Application Support/com.inlucent.kernel/session-lifecycle.jsonl");
    let started = fs::read_to_string(&diagnostics).unwrap();
    let host = started
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["event"] == "host_started")
        .unwrap();
    assert!(String::from_utf8_lossy(&job.stdout).contains(&format!("pid = {}", host["hostPid"])));
    let pid: i32 = fs::read_to_string(root.join("viewer"))
        .unwrap()
        .parse()
        .unwrap();
    let script = format!(
        r#"ObjC.import('AppKit');
        let viewer = $.NSRunningApplication.runningApplicationWithProcessIdentifier({pid});
        if (ObjC.unwrap(viewer.bundleIdentifier) !== 'com.inlucent.{name}' || !viewer.forceTerminate) throw Error('Force Quit failed');"#
    );
    assert!(
        Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", &script])
            .status()
            .unwrap()
            .success()
    );
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "viewer did not terminate"
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        isolated(&env::current_exe().unwrap(), &root)
            .args([
                "--exact",
                "active_turn_survives_client_restart",
                "--nocapture"
            ])
            .env("KEEPER_CLIENT_PHASE", "resume")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        fs::read_to_string(root.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}
