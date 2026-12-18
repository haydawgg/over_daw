use plughost_core::{Layout, ProcessConfig, SampleFormat};

pub(crate) fn config() -> ProcessConfig {
    ProcessConfig::new(
        48_000.0,
        512,
        SampleFormat::F32,
        Layout::Stereo,
        Layout::Stereo,
    )
}

/// What `read` gives while another thread holds `engine`. A read that waits for the engine
/// returns only once the holder gives up waiting for it, and fails.
#[cfg(all(feature = "au", target_os = "macos"))]
pub(crate) fn while_busy<T: Send + 'static, R>(
    engine: std::sync::Arc<std::sync::Mutex<T>>,
    read: impl FnOnce() -> R,
) -> R {
    use std::sync::mpsc;
    let (entered, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let _engine = engine.lock().unwrap();
        entered.send(()).unwrap();
        resume
            .recv_timeout(std::time::Duration::from_secs(10))
            .is_ok()
    });
    ready.recv().unwrap();
    let read = read();
    let _ = release.send(());
    assert!(
        worker.join().unwrap(),
        "the read waited for the processing engine"
    );
    read
}
