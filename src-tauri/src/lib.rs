mod acp;
mod discovery;

use tauri::Manager;

/// Each live session is a child process with three pipes; the default limit of
/// 256 descriptors for a macOS app would cap the client near eighty sessions.
#[cfg(unix)]
fn raise_descriptor_limit() {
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
#[cfg(unix)]
fn adopt_shell_path() {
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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(unix)]
    {
        raise_descriptor_limit();
        adopt_shell_path();
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(acp::Backend::default())
        .invoke_handler(tauri::generate_handler![
            discovery::discover_harnesses,
            acp::acp_connect,
            acp::acp_request,
            acp::acp_cancel,
            acp::acp_disconnect,
            acp::acp_permission,
            acp::acp_elicitation,
            acp::acp_list_sessions,
            acp::acp_delete_session,
            acp::acp_read_media,
            acp::kit_cli,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build Tauri application")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                tauri::async_runtime::block_on(app.state::<acp::Backend>().shutdown());
            }
        });
}
