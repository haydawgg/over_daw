//! OverDAW desktop entry point.
// Release builds are GUI apps on Windows: no console window opens beside
// OverDAW. Debug builds keep the console for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> eframe::Result {
    daw_ui::run()
}
