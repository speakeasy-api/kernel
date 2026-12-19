mod acp;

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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(unix)]
    raise_descriptor_limit();
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(acp::Backend::default())
        .invoke_handler(tauri::generate_handler![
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
