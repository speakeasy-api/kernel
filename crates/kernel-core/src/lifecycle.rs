//! Best-effort session diagnostics. Never log ACP bodies, command lines or stderr.
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::{mpsc, OnceLock},
    time::SystemTime,
};

const LIMIT: u64 = 2 * 1024 * 1024;

pub(crate) fn record(event: Value) {
    if cfg!(test) {
        return;
    }
    // Session callbacks can hold the registry lock. Neither disk I/O nor a
    // stalled log consumer should delay a prompt, cancellation or reconnect.
    static LOG: OnceLock<mpsc::SyncSender<Value>> = OnceLock::new();
    let tx = LOG.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(256);
        let _ = std::thread::Builder::new()
            .name("session-log".into())
            .spawn(move || {
                let Ok(dir) = crate::data_dir() else { return };
                if fs::create_dir_all(&dir).is_err() {
                    return;
                }
                for event in rx {
                    let _ = append(&dir, event);
                }
            });
        tx
    });
    let _ = tx.try_send(stamp(event));
}

fn stamp(mut event: Value) -> Value {
    event["atMs"] = (SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64)
        .into();
    // Desktop-side reports carry the socket peer's PID, not the writer's.
    if event.get("desktopPid").is_none() {
        event["hostPid"] = std::process::id().into();
    }
    event
}

// An I/O error's Display text may contain a path, an agent response or a
// malformed IPC message. Only persist the classification and OS error number.
#[cfg(unix)]
pub(crate) fn io_event(name: &str, error: Option<&io::Error>) -> Value {
    let mut event = serde_json::json!({"event": name});
    if let Some(error) = error {
        event["errorKind"] = format!("{:?}", error.kind()).into();
        event["errno"] = error.raw_os_error().into();
    }
    event
}

#[cfg(unix)]
pub(crate) fn run_host(run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    // The asynchronous writer may not have run by the time the process exits.
    // Write startup, panics and terminal status directly outside registry locks.
    fn persist(event: Value) {
        if let Ok(dir) = crate::data_dir() {
            if fs::create_dir_all(&dir).is_ok() {
                let _ = append(&dir, stamp(event));
            }
        }
    }

    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Panic payloads can contain user data. Keep only the code location.
        let location = info.location().map(|loc| {
            let file = Path::new(loc.file()).file_name().unwrap_or_default();
            format!("{}:{}:{}", file.to_string_lossy(), loc.line(), loc.column())
        });
        persist(serde_json::json!({"event": "host_panic", "location": location}));
        previous(info);
    }));
    persist(serde_json::json!({"event": "host_started"}));
    let result = run();
    persist(io_event("host_exited", result.as_ref().err()));
    result
}

fn append(dir: &Path, event: Value) -> io::Result<()> {
    let path = dir.join("session-lifecycle.jsonl");
    if fs::metadata(&path).is_ok_and(|m| m.len() >= LIMIT) {
        fs::rename(&path, dir.join("session-lifecycle.previous.jsonl"))?;
    }
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut line = serde_json::to_vec(&event)?;
    line.push(b'\n');
    options
        .create(true)
        .append(true)
        .open(path)?
        .write_all(&line)
}

#[test]
fn rotates_whole_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-lifecycle.jsonl");
    fs::File::create(&path).unwrap().set_len(LIMIT).unwrap();
    append(dir.path(), serde_json::json!({"event":"exit"})).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "{\"event\":\"exit\"}\n");
    assert!(dir.path().join("session-lifecycle.previous.jsonl").exists());
}

#[cfg(unix)]
#[test]
fn host_errors_omit_payloads() {
    let error = io::Error::new(io::ErrorKind::InvalidData, "private message");
    let event = stamp(io_event("host_exited", Some(&error)));
    assert_eq!(event["errorKind"], "InvalidData");
    assert_eq!(event["hostPid"], std::process::id());
    assert!(event["atMs"].is_u64());
    assert!(!event.to_string().contains("private message"));
    let error = io::Error::from_raw_os_error(libc::EMFILE);
    assert_eq!(io_event("host_exited", Some(&error))["errno"], libc::EMFILE);
}
