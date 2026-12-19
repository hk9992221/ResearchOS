#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(error) = researchos_native::run() {
        eprintln!("researchos-native failed to start: {error}");
        std::process::exit(1);
    }
}
