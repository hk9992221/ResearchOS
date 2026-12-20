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
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    for file in ["client.js", "commands.js", "researchos.js", "writing.js"] {
        let src = Path::new("../packages/core/dist/cli").join(file);
        println!("cargo:rerun-if-changed={}", src.display());
        let content = match std::fs::read(&src) {
            Ok(data) => data,
            Err(_) if std::env::var("PROFILE").as_deref() != Ok("release") => Vec::new(),
            Err(_) => panic!("Build the CLI with pnpm build:libs before packaging"),
        };
        std::fs::write(out.join(file), content).expect("stage CLI assets");
    }
    tauri_build::build();
}
