mod acp;

use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(acp::Backend::default())
        .invoke_handler(tauri::generate_handler![
            acp::acp_connect,
            acp::acp_prompt,
            acp::acp_cancel,
            acp::acp_disconnect,
            acp::acp_permission,
            acp::acp_set_mode,
            acp::acp_set_model,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build Tauri application")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                tauri::async_runtime::block_on(app.state::<acp::Backend>().shutdown());
            }
        });
}
