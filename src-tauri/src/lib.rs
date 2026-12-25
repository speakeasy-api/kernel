#[cfg(desktop)]
mod acp;
#[cfg(desktop)]
pub use acp::management::management_stdio;
#[cfg(desktop)]
mod discovery;
#[cfg(desktop)]
mod host;
mod mesh;

#[cfg(desktop)]
mod startup;
#[cfg(desktop)]
pub use startup::daemon;
#[cfg(desktop)]
use startup::data_dir;
#[cfg(all(desktop, unix))]
pub use startup::session_host;
#[cfg(desktop)]
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(all(desktop, unix))]
    {
        startup::raise_descriptor_limit();
        startup::adopt_shell_path();
    }
    let builder = tauri::Builder::default()
        .manage(mesh::Client::default())
        .setup(|app| {
            #[cfg(desktop)]
            tauri::async_runtime::spawn(mesh::requests::listen(app.handle().clone()));
            tauri::async_runtime::spawn(mesh::supervise(app.handle().clone()));
            Ok(())
        })
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init());
    #[cfg(desktop)]
    let builder = builder
        .manage(acp::Backend::default())
        .invoke_handler(tauri::generate_handler![
            mesh::mesh_status,
            mesh::mesh_invite,
            mesh::discovery::mesh_discover,
            mesh::requests::mesh_request,
            mesh::requests::mesh_respond,
            mesh::provision::mesh_provision,
            mesh::local_session,
            mesh::mesh_join,
            mesh::mesh_leave,
            mesh::mesh_call,
            discovery::discover_harnesses,
            acp::acp_connect,
            acp::acp_management_reply,
            acp::acp_request,
            acp::acp_cancel,
            acp::acp_disconnect,
            acp::acp_permission,
            acp::acp_approvals,
            acp::acp_set_approval,
            acp::acp_elicitation,
            acp::acp_list_sessions,
            acp::acp_delete_session,
            acp::acp_read_media,
            acp::acp_read_text,
            acp::kit_cli,
        ]);
    #[cfg(mobile)]
    let builder = builder
        .plugin(tauri_plugin_barcode_scanner::init())
        .invoke_handler(tauri::generate_handler![
            mesh::mesh_status,
            mesh::mesh_join,
            mesh::mesh_leave,
            mesh::mesh_call,
        ]);
    builder
        .build(tauri::generate_context!())
        .expect("failed to build Tauri application")
        .run(|_app, _event| {
            #[cfg(desktop)]
            if matches!(_event, tauri::RunEvent::Exit) {
                tauri::async_runtime::block_on(_app.state::<mesh::Client>().shutdown());
                tauri::async_runtime::block_on(_app.state::<acp::Backend>().shutdown());
            }
        });
}
