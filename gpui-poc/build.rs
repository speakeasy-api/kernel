fn main() {
    for name in ["desktop", "mobile", "native_gpui"] {
        println!("cargo::rustc-check-cfg=cfg({name})");
    }
    println!("cargo::rustc-cfg=native_gpui");
    println!("cargo:rerun-if-changed=build.rs");
    if matches!(
        std::env::var("CARGO_CFG_TARGET_OS").as_deref(),
        Ok("macos" | "ios")
    ) {
        println!("cargo:rerun-if-changed=ios/Attention.m");
        println!("cargo:rerun-if-changed=ios/Preview.m");
        println!("cargo:rustc-link-lib=framework=WebKit");
        cc::Build::new()
            .files(["ios/Attention.m", "ios/Preview.m"])
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("kernel_attention");
        println!("cargo:rustc-link-lib=framework=UserNotifications");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("ios") {
        println!("cargo:rerun-if-changed=ios");
        cc::Build::new()
            .files(["ios/Bridge.m", "ios/Scanner.m", "ios/Media.m"])
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("kernel_ios");
        for framework in [
            "UIKit",
            "AVFoundation",
            "CoreImage",
            "PhotosUI",
            "Photos",
            "UniformTypeIdentifiers",
            "ImageIO",
            "CoreMedia",
            "CoreGraphics",
            "QuartzCore",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
    match std::env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() {
        "ios" | "android" => println!("cargo::rustc-cfg=mobile"),
        _ => println!("cargo::rustc-cfg=desktop"),
    }
}
