use std::io::{self, Write};

#[tauri::command]
fn ready() -> bool {
    println!("READY");
    io::stdout().flush().unwrap();
    std::env::args().any(|a| a == "--soak")
}

#[tauri::command]
fn finish(app: tauri::AppHandle, samples: serde_json::Value) {
    println!("BENCH {samples}");
    io::stdout().flush().unwrap();
    app.exit(0);
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![ready, finish])
        .setup(|app| {
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(120));
                eprintln!("WebKit benchmark timed out");
                handle.exit(1);
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("WebKit benchmark failed");
}
