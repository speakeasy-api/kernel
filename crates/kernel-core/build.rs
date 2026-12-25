fn main() {
    for name in ["desktop", "mobile"] {
        println!("cargo::rustc-check-cfg=cfg({name})");
    }
    println!("cargo:rerun-if-changed=build.rs");
    match std::env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() {
        "ios" | "android" => println!("cargo::rustc-cfg=mobile"),
        _ => println!("cargo::rustc-cfg=desktop"),
    }
}
