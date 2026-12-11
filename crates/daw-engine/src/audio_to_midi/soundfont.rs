use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use daw_core::ClapPluginConfig;

use crate::clap_host::BUILTIN_BUNDLE_PATH;

use super::profile::{InstrumentRole, StemProfile};
use super::stems::ensure_model_cached;
use super::{Result, model_cache_dir};

pub const DEFAULT_SOUNDFONT_URL: &str = "https://huggingface.co/AEmotionStudio/muscriptor-models/resolve/main/shared/MuseScore_General.sf2";
pub const DEFAULT_SOUNDFONT_FILE: &str = "MuseScore_General.sf2";
pub const DEFAULT_SOUNDFONT_SHA256: &str =
    "ee51d2c4b1525e70f19a45909c4fd7a2e26d91d115fa89dbf5a6bc413d8b9bf3";

#[must_use]
pub fn soundfont_cache_dir() -> PathBuf {
    model_cache_dir().join("soundfonts")
}

/// Checks env override, OverDAW cache, and common OS SoundFont locations without touching the network.
#[must_use]
pub fn find_available_soundfont() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("OVERDAW_SOUNDFONT_PATH") {
        let p = PathBuf::from(path.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let cached = soundfont_cache_dir().join(DEFAULT_SOUNDFONT_FILE);
    if cached.is_file() && std::fs::metadata(&cached).map_or(0, |m| m.len()) > 1024 {
        return Some(cached);
    }
    let system_candidates = [
        "/usr/share/sounds/sf2/MuseScore_General.sf2",
        "/usr/share/soundfonts/MuseScore_General.sf2",
        "/usr/share/sounds/sf2/FluidR3_GM.sf2",
        "/usr/share/soundfonts/FluidR3_GM.sf2",
        "/usr/share/sounds/sf2/GeneralUser_GS.sf2",
        "/usr/share/soundfonts/GeneralUser_GS.sf2",
        "/usr/share/sounds/sf2/default-GM.sf2",
    ];
    for candidate in system_candidates {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

/// Downloads and SHA-256-verifies `MuseScore_General.sf2` (MIT, ~215 MB) if no SoundFont is present.
pub fn ensure_default_soundfont(cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<PathBuf> {
    if let Some(existing) = find_available_soundfont() {
        progress(1.0);
        return Ok(existing);
    }
    let url = std::env::var("OVERDAW_SOUNDFONT_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_SOUNDFONT_URL.to_owned());
    let expected_sha = if url == DEFAULT_SOUNDFONT_URL {
        Some(DEFAULT_SOUNDFONT_SHA256)
    } else {
        None
    };
    let dir = soundfont_cache_dir();
    ensure_model_cached(
        &dir,
        DEFAULT_SOUNDFONT_FILE,
        &url,
        expected_sha,
        cancel,
        progress,
        |dest, cancel, progress| download_soundfont(&url, dest, cancel, progress),
    )
}

fn download_soundfont(
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<()> {
    use std::io::{Read, Write};
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(60))
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|err| super::msg(format!("could not download SoundFont {url}: {err}")))?;
    let total: u64 = response
        .header("Content-Length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut reader = response.into_reader();
    let mut file = std::fs::File::create(dest)?;
    let mut buf = [0_u8; 64 * 1024];
    let mut received: u64 = 0;
    loop {
        super::check_cancelled(cancel)?;
        let read = reader.read(&mut buf)?;
        if read == 0 {
            break;
        }
        file.write_all(&buf[..read])?;
        received += read as u64;
        if total > 0 {
            progress(0.95 * received as f32 / total as f32);
        }
    }
    file.sync_all()?;
    if total > 0 && received != total {
        return Err(super::msg(format!(
            "SoundFont download incomplete: {received} of {total} bytes"
        )));
    }
    Ok(())
}

/// Builds an `OverDAW GM Player` CLAP plugin config for a given GM program or drum kit.
#[must_use]
pub fn gm_player_config(
    sf2_path: &Path,
    program: u8,
    drum_mode: bool,
    role_hint: Option<InstrumentRole>,
) -> ClapPluginConfig {
    let (reverb, chorus) = match role_hint {
        Some(
            InstrumentRole::AcousticKit
            | InstrumentRole::Electronic808Kit
            | InstrumentRole::CrispDanceKit
            | InstrumentRole::LoFiKit,
        ) => (0.14, 0.0),
        Some(
            InstrumentRole::Sub808Bass
            | InstrumentRole::WarmElectricBass
            | InstrumentRole::SynthBass,
        ) => (0.05, 0.0),
        Some(InstrumentRole::StringsPad | InstrumentRole::VocalHarmony) => (0.42, 0.25),
        Some(InstrumentRole::CleanElectricGuitar | InstrumentRole::ElectricPiano) => (0.28, 0.22),
        _ => (0.24, 0.10),
    };
    let name = if drum_mode {
        format!("GM Drums (Kit {program})")
    } else {
        let idx = usize::from(program.min(127));
        format!("GM: {}", daw_plugins::GM_PROGRAM_NAMES[idx])
    };
    let state_blob = daw_plugins::pack_gm_state(
        &sf2_path.to_string_lossy(),
        program,
        drum_mode,
        0,
        reverb,
        chorus,
        0.0,
    )
    .into();
    ClapPluginConfig {
        bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: daw_plugins::GM_PLAYER_ID.to_owned(),
        plugin_name: name,
        state_blob,
        ..Default::default()
    }
}

/// Configures a track with `OverDAW GM Player` + light mix-matched volume/pan/width.
#[allow(
    clippy::too_many_arguments,
    reason = "mirrors configure_track_for_role's flat parameter list"
)]
pub fn configure_track_for_gm(
    track: &mut daw_core::Track,
    sf2_path: &Path,
    program: u8,
    drum_mode: bool,
    role_hint: InstrumentRole,
    profile: &StemProfile,
    reference_lufs: f32,
    match_mix_levels: bool,
) {
    track.clap_instrument = Some(gm_player_config(
        sf2_path,
        program,
        drum_mode,
        Some(role_hint),
    ));
    track.clap_effects.clear();
    track.filter = daw_core::FilterParams::default();

    // Subtle mix-hygiene EQ on melodic tracks so low-end stays tight.
    if !drum_mode
        && !matches!(
            role_hint,
            InstrumentRole::Sub808Bass
                | InstrumentRole::WarmElectricBass
                | InstrumentRole::SynthBass
        )
    {
        let hpf = match role_hint {
            InstrumentRole::AcousticPiano | InstrumentRole::ElectricPiano => 65.0,
            _ => 105.0,
        };
        let state = daw_plugins::preset_state(daw_plugins::EQ_ID, &[(0, 1.0), (1, hpf)])
            .unwrap_or_default()
            .into();
        track.clap_effects.push(ClapPluginConfig {
            bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: daw_plugins::EQ_ID.to_owned(),
            plugin_name: "OverDAW EQ".to_owned(),
            state_blob: state,
            ..Default::default()
        });
    }

    if match_mix_levels {
        let rel_db = if profile.integrated_lufs.is_finite() && reference_lufs.is_finite() {
            (profile.integrated_lufs - reference_lufs).clamp(-14.0, 4.0)
        } else {
            0.0
        };
        track.volume = (0.85 * 10.0_f32.powf(rel_db / 20.0)).clamp(0.28, 1.2);
        let pan_scale = if drum_mode
            || matches!(
                role_hint,
                InstrumentRole::Sub808Bass
                    | InstrumentRole::WarmElectricBass
                    | InstrumentRole::SynthBass
            ) {
            0.15
        } else {
            0.75
        };
        track.pan = (profile.pan * pan_scale).clamp(-0.85, 0.85);
        track.stereo_width = profile.stereo_width.clamp(0.4, 1.5);
    }
}
