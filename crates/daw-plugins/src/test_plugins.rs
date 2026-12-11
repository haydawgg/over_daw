//! Deliberately misbehaving CLAP plug-ins for isolation tests (Plan 7.4,
//! milestone 1). **Only compiled with the `test-plugins` feature** and only
//! meant to be loaded by the probe worker or the future out-of-process host:
//! one aborts the process, one hangs, one exceeds a real-time deadline.
//!
//! Build the bundle with:
//!
//! ```text
//! cargo build -p overdaw-clap --features test-plugins
//! ```

use std::time::Duration;

use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};

use crate::framework::{Kernel, PluginInfo};

pub struct CrashPlugin {
    blocks: u64,
}

impl Kernel for CrashPlugin {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.test.crash",
        name: "OverDAW Test Crash",
        description: "Aborts the host process after a few blocks (isolation tests only)",
        features: &[AUDIO_EFFECT, STEREO],
        instrument: false,
        has_sidechain: false,
        params: &[],
    };

    fn new(_sample_rate: f32, _max_frames: usize) -> Self {
        Self { blocks: 0 }
    }

    fn reset(&mut self) {
        self.blocks = 0;
    }

    fn render(&mut self, _params: &[f32], left: &mut [f32], right: &mut [f32]) {
        self.blocks += 1;
        if self.blocks > 2 {
            // A real segfault, from the host's point of view.
            std::process::abort();
        }
        left.fill(0.0);
        right.fill(0.0);
    }
}

pub struct HangPlugin;

impl Kernel for HangPlugin {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.test.hang",
        name: "OverDAW Test Hang",
        description: "Blocks forever in process() (isolation tests only)",
        features: &[AUDIO_EFFECT, STEREO],
        instrument: false,
        has_sidechain: false,
        params: &[],
    };

    fn new(_sample_rate: f32, _max_frames: usize) -> Self {
        Self
    }

    fn reset(&mut self) {}

    fn render(&mut self, _params: &[f32], _left: &mut [f32], _right: &mut [f32]) {
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
}

pub struct SlowPlugin;

impl Kernel for SlowPlugin {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.test.slow",
        name: "OverDAW Test Slow",
        description: "Takes 20 ms per block regardless of block size (isolation tests only)",
        features: &[AUDIO_EFFECT, STEREO],
        instrument: false,
        has_sidechain: false,
        params: &[],
    };

    fn new(_sample_rate: f32, _max_frames: usize) -> Self {
        Self
    }

    fn reset(&mut self) {}

    fn render(&mut self, _params: &[f32], left: &mut [f32], right: &mut [f32]) {
        std::thread::sleep(Duration::from_millis(20));
        left.fill(0.0);
        right.fill(0.0);
    }
}
