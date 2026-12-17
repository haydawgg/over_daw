//! OverDAW desktop entry point. The application lives in the `daw_ui`
//! library so tests, benchmarks and other tools can build on it.

fn main() -> eframe::Result {
    daw_ui::run()
}
