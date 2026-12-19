use std::path::Path;

fn main() {
    let ui = Path::new("../out/tauri/ui");
    if !ui.join("index.html").is_file() {
        // Cargo tests only exercise Rust. Distributable builds require the
        // real renderer and must never ship an empty application window.
        if std::env::var("PROFILE").as_deref() == Ok("release") {
            panic!("Build the ResearchOS renderer first with pnpm build:tauri:ui");
        }
        std::fs::create_dir_all(ui).expect("create test assets directory");
    }
    println!("cargo:rerun-if-changed=../out/tauri/ui");
    println!("cargo:rerun-if-changed=../resources/appicon.ico");
    println!("cargo:rerun-if-changed=plugin-host/host.mjs");
    tauri_build::build();
}
