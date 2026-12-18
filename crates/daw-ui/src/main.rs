//! OverDAW desktop entry point. All normal launches still go to the DAW.
// Release builds are GUI apps on Windows: no console window opens beside
// OverDAW. Debug builds keep the console for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod groove_studies;

fn main() -> eframe::Result {
    if std::env::args_os().skip(1).eq(["--groove-studies"]) {
        groove_studies::run()
    } else {
        daw_ui::run()
    }
}
