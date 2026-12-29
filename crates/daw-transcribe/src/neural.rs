//! ONNX Runtime setup shared by every neural model.
//!
//! Developer builds (`onnx`) link the runtime into the app. Installers
//! (`bundled-neural`) ship it as a separate library, opened the first time a
//! model is needed: on a computer that cannot load it, OverDAW still starts
//! and the callers fall back to the built-in detectors.

use std::path::Path;
#[cfg(feature = "bundled-neural")]
use std::path::PathBuf;
use std::sync::OnceLock;

use super::{Result, msg};

/// Folder the installers put the runtime, models and their licenses in.
#[cfg(feature = "bundled-neural")]
const BUNDLE_DIR: &str = "neural";

#[cfg(all(feature = "bundled-neural", target_os = "windows"))]
const RUNTIME_FILE: &str = "onnxruntime.dll";
#[cfg(all(feature = "bundled-neural", target_os = "macos"))]
const RUNTIME_FILE: &str = "libonnxruntime.dylib";
#[cfg(all(
    feature = "bundled-neural",
    not(any(target_os = "windows", target_os = "macos"))
))]
const RUNTIME_FILE: &str = "libonnxruntime.so";

/// Where `relative` may be installed, given the folder of the executable:
/// beside it (Windows), in the app bundle (macOS) or in `lib/overdaw`
/// (`.deb` and AppImage).
#[cfg(feature = "bundled-neural")]
fn bundled_file(exe_dir: &Path, relative: &str) -> Option<PathBuf> {
    [
        exe_dir.join(BUNDLE_DIR),
        exe_dir.join("../Resources").join(BUNDLE_DIR),
        // Code in a macOS bundle belongs in Frameworks, where it gets signed.
        exe_dir.join("../Frameworks"),
        exe_dir.join("../lib/overdaw").join(BUNDLE_DIR),
    ]
    .into_iter()
    .map(|dir| dir.join(relative))
    .find(|path| path.is_file())
}

#[cfg(feature = "bundled-neural")]
fn exe_dir() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.to_path_buf())
}

/// The installed copy of a model, if this package has one.
#[cfg(feature = "bundled-neural")]
#[must_use]
pub fn bundled_model(file_name: &str) -> Option<PathBuf> {
    bundled_file(&exe_dir()?, file_name)
}

#[cfg(feature = "bundled-neural")]
fn load_bundled_runtime() -> std::result::Result<ort::environment::EnvironmentBuilder, String> {
    let path = exe_dir()
        .and_then(|dir| bundled_file(&dir, RUNTIME_FILE))
        .ok_or("the neural engine is not installed")?;
    let first = ort::init_from(&path);
    // The runtime needs Microsoft's C++ libraries, which a clean Windows
    // lacks. Prefer the system's copies; plug-ins in this process share them.
    #[cfg(target_os = "windows")]
    let first = first.or_else(|_| {
        for name in [
            "vcruntime140.dll",
            "vcruntime140_1.dll",
            "msvcp140.dll",
            "msvcp140_1.dll",
        ] {
            let _ = ort::util::preload_dylib(path.with_file_name(name));
        }
        ort::init_from(&path)
    });
    first.map_err(|err| err.to_string())
}

/// The process-wide ONNX Runtime environment. ONNX Runtime permits only
/// one environment per process, so sessions for HTDemucs and Basic Pitch
/// must share it; creating a second one makes every later session fail.
pub(crate) fn ort_environment() -> Result<&'static ort::environment::Environment> {
    static ENV: OnceLock<std::result::Result<ort::environment::Environment, String>> =
        OnceLock::new();
    ENV.get_or_init(|| {
        #[cfg(feature = "bundled-neural")]
        let builder = load_bundled_runtime()?;
        #[cfg(not(feature = "bundled-neural"))]
        let builder = ort::init();
        builder
            .with_name("overdaw-audio-to-midi")
            .with_telemetry(false)
            .build()
            .map_err(|err| err.to_string())
    })
    .as_ref()
    .map_err(|err| msg(format!("ONNX Runtime init failed: {err}")))
}

/// Builds a session on the best available execution provider.
///
/// Provider probing happens ONCE per process (the winner — and failures
/// before it — are cached), so a machine without the preferred EP does
/// not pay a failed `commit_from_file` per model per stem.
/// `OVERDAW_ONNX_PROVIDER=cpu|cuda|directml|coreml|rocm|migraphx`
/// overrides the choice at runtime.
#[allow(
    clippy::vec_init_then_push,
    reason = "provider trials are cfg-gated per platform/EP"
)]
pub fn load_onnx_session(path: &Path) -> Result<ort::session::Session> {
    use ort::ep::CPU;
    let env = ort_environment()?;
    let cpu = || CPU::default().with_arena_allocator(true).build();
    let build =
        |providers: Vec<ort::ep::ExecutionProviderDispatch>| -> Result<ort::session::Session> {
            let builder = ort::session::Session::builder(env)
                .map_err(|err| msg(format!("ONNX session builder failed: {err}")))?;
            let mut builder = builder
                .with_execution_providers(providers)
                .map_err(|err| msg(format!("ONNX session options failed: {err}")))?;
            builder = builder
                .with_intra_op_spinning(false)
                .map_err(|err| msg(format!("ONNX session options failed: {err}")))?;
            builder.commit_from_file(path).map_err(|err| {
                msg(format!(
                    "could not load ONNX model {}: {err}",
                    path.display()
                ))
            })
        };

    // `mut` is only used when a GPU execution-provider feature pushes a
    // trial; the plain `onnx` build has none.
    #[allow(clippy::type_complexity, unused_mut)]
    let mut trials: Vec<(&str, Box<dyn Fn() -> ort::ep::ExecutionProviderDispatch>)> = Vec::new();
    #[cfg(feature = "cuda")]
    trials.push(("cuda", Box::new(|| ort::ep::CUDA::default().build())));
    #[cfg(all(feature = "directml", target_os = "windows"))]
    trials.push((
        "directml",
        Box::new(|| ort::ep::DirectML::default().build()),
    ));
    #[cfg(all(feature = "coreml", target_os = "macos"))]
    trials.push(("coreml", Box::new(|| ort::ep::CoreML::default().build())));
    #[cfg(all(feature = "rocm", target_os = "linux"))]
    trials.push(("rocm", Box::new(|| ort::ep::ROCm::default().build())));
    #[cfg(all(feature = "migraphx", target_os = "linux"))]
    trials.push((
        "migraphx",
        Box::new(|| ort::ep::MIGraphX::default().build()),
    ));

    let override_name = std::env::var("OVERDAW_ONNX_PROVIDER")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty());
    if override_name.as_deref() == Some("cpu") {
        return build(vec![cpu()]);
    }

    static PROVIDER_CACHE: OnceLock<std::sync::Mutex<Option<usize>>> = OnceLock::new();
    let cache = PROVIDER_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    // An explicit override always scans from the first trial (the
    // cached winner may sit later in the list than the wanted EP).
    let start_idx = if override_name.is_some() {
        0
    } else {
        cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .unwrap_or(0)
            .min(trials.len().saturating_sub(1))
    };

    for (idx, (name, make)) in trials.iter().enumerate().skip(start_idx) {
        if let Some(want) = &override_name
            && want != name
        {
            continue;
        }
        match build(vec![make(), cpu()]) {
            Ok(session) => {
                *cache.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(idx);
                return Ok(session);
            }
            Err(err) => {
                eprintln!("overdaw: {name} EP unavailable ({err}); trying next provider");
            }
        }
    }
    build(vec![cpu()])
}

#[cfg(all(test, feature = "bundled-neural"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn finds_installed_files_in_every_package_layout() {
        for (exe, installed) in [
            ("app", "app/neural"),
            ("Contents/MacOS", "Contents/Resources/neural"),
            ("Contents/MacOS", "Contents/Frameworks"),
            ("usr/bin", "usr/lib/overdaw/neural"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let exe = root.path().join(exe);
            let dir = root.path().join(installed);
            std::fs::create_dir_all(&exe).unwrap();
            assert_eq!(bundled_file(&exe, "x.onnx"), None);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("x.onnx"), b"model").unwrap();
            let found = bundled_file(&exe, "x.onnx").unwrap();
            assert_eq!(std::fs::read(found).unwrap(), b"model");
        }
    }

    #[test]
    fn a_missing_runtime_is_an_error_not_a_crash() {
        let err = ort_environment().unwrap_err().to_string();
        assert!(err.contains("not installed"), "{err}");
    }
}
