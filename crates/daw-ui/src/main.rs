//! OverDAW desktop entry point. The application lives in the `daw_ui`
//! library so tests, benchmarks and other tools can build on it.

// Release builds are GUI apps on Windows: no console window opens beside
// OverDAW. Debug builds keep the console for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> eframe::Result {
    daw_ui::run()
}
