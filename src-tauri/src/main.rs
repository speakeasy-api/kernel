// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(all(desktop, unix))]
    if std::env::args().nth(1).as_deref() == Some("--session-host") {
        if let Err(e) = kernel_lib::session_host() {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(desktop)]
    if std::env::args().nth(1).as_deref() == Some("--daemon") {
        if let Err(e) = kernel_lib::daemon() {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    kernel_lib::run()
}
