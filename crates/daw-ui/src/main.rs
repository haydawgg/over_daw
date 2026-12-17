//! OverDAW desktop entry point. All normal launches still go to the DAW.
mod groove_studies;

fn main() -> eframe::Result {
    if std::env::args_os().skip(1).eq(["--groove-studies"]) {
        groove_studies::run()
    } else {
        daw_ui::run()
    }
}
