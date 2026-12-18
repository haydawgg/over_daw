//! VST3 on Linux, DAW side: search paths, bundle checks, scan records and
//! the saved-state wrapper. Plug-in code only ever runs in
//! `overdaw-plugin-host` (`crate::vst3_host`); nothing here loads a module.
//!
//! IDs are `vst3:<class id>`, the same as the Windows and macOS bridge, and
//! a project stores `plughost_core::PluginState` bytes, also as there, so a
//! VST3 plug-in's settings move between systems.

use super::*;
use std::io::{Read, Write};

use crate::child_host::{read_str, read_u32, write_str, write_u32};

/// Prefix of the stable plug-in ID: `vst3:<class id>`.
pub const VST3_ID_PREFIX: &str = "vst3:";

const SCAN_FORMAT_VERSION: u32 = 1;
const MAX_SCAN_RECORDS: usize = 1 << 12;
const MAX_SCAN_CATEGORIES: usize = 32;

/// The helper's save reply: magic, a value table for the DAW's generic
/// controls (ID, value, the plug-in's text), then the project state. The
/// DAW keeps only the state.
const STATE_MAGIC: &[u8; 5] = b"ODVS4";
const MAX_STATE_VALUES: usize = 1 << 16;

/// Whether `plugin_id` names a VST3 plug-in.
#[must_use]
pub fn is_vst3_plugin_id(plugin_id: &str) -> bool {
    plugin_id.starts_with(VST3_ID_PREFIX)
}

/// Whether `path` is a VST3 bundle `overdaw-plugin-host` hosts (Linux).
#[must_use]
pub fn is_linux_vst3_bundle(path: &Path) -> bool {
    cfg!(target_os = "linux")
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("vst3"))
        && path.is_dir()
}

/// VST3 search directories on Linux: every `VST3_PATH` entry, then the
/// SDK's standard ones.
#[must_use]
pub fn default_vst3_search_paths() -> Vec<PathBuf> {
    vst3_search_paths_from(
        std::env::var_os("VST3_PATH").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

pub(super) fn vst3_search_paths_from(
    vst3_path: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut push = |path: PathBuf| {
        if !path.as_os_str().is_empty() && !paths.contains(&path) {
            paths.push(path);
        }
    };
    if let Some(list) = vst3_path {
        std::env::split_paths(list).for_each(&mut push);
    }
    if let Some(home) = home {
        push(PathBuf::from(home).join(".vst3"));
    }
    push(PathBuf::from("/usr/lib/vst3"));
    push(PathBuf::from("/usr/local/lib/vst3"));
    paths
}

/// One class as `overdaw-plugin-host --scan-vst3` reports it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Vst3ScanRecord {
    pub class_id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub instrument: bool,
    pub effect: bool,
    /// Sub-categories (`Fx`, `EQ`, `Instrument|Synth`...).
    pub categories: Vec<String>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn write_vst3_scan(
    out: &mut impl Write,
    records: &[Vst3ScanRecord],
) -> std::io::Result<()> {
    write_u32(out, SCAN_FORMAT_VERSION)?;
    let records = &records[..records.len().min(MAX_SCAN_RECORDS)];
    write_u32(out, records.len() as u32)?;
    for record in records {
        write_str(out, &record.class_id)?;
        write_str(out, &record.name)?;
        write_str(out, &record.vendor)?;
        write_str(out, &record.version)?;
        out.write_all(&[u8::from(record.instrument) | (u8::from(record.effect) << 1)])?;
        let categories = &record.categories[..record.categories.len().min(MAX_SCAN_CATEGORIES)];
        write_u32(out, categories.len() as u32)?;
        for category in categories {
            write_str(out, category)?;
        }
    }
    Ok(())
}

fn bad_data(message: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

pub(crate) fn read_vst3_scan(input: &mut impl Read) -> std::io::Result<Vec<Vst3ScanRecord>> {
    if read_u32(input)? != SCAN_FORMAT_VERSION {
        return Err(bad_data("unknown VST3 scan format"));
    }
    let count = read_u32(input)? as usize;
    if count > MAX_SCAN_RECORDS {
        return Err(bad_data("too many VST3 scan records"));
    }
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        let class_id = read_str(input)?;
        let name = read_str(input)?;
        let vendor = read_str(input)?;
        let version = read_str(input)?;
        let mut kind = [0_u8; 1];
        input.read_exact(&mut kind)?;
        let category_count = read_u32(input)? as usize;
        if category_count > MAX_SCAN_CATEGORIES {
            return Err(bad_data("too many VST3 categories"));
        }
        let categories = (0..category_count)
            .map(|_| read_str(input))
            .collect::<std::io::Result<_>>()?;
        records.push(Vst3ScanRecord {
            class_id,
            name,
            vendor,
            version,
            instrument: kind[0] & 1 != 0,
            effect: kind[0] & 2 != 0,
            categories,
        });
    }
    Ok(records)
}

/// Parses a scan reply into browser entries for `bundle`, as the bridge
/// describes VST3 classes on Windows and macOS.
pub(crate) fn parse_vst3_scan(
    bundle: &Path,
    input: &mut impl Read,
) -> std::io::Result<Vec<DiscoveredClapPlugin>> {
    let non_empty = |text: &str| Some(text.trim().to_owned()).filter(|t| !t.is_empty());
    Ok(read_vst3_scan(input)?
        .into_iter()
        .filter(|record| (record.instrument || record.effect) && !record.class_id.trim().is_empty())
        .map(|record| DiscoveredClapPlugin {
            path: bundle.to_path_buf(),
            id: format!("{VST3_ID_PREFIX}{}", record.class_id),
            name: non_empty(&record.name).unwrap_or_else(|| record.class_id.clone()),
            vendor: non_empty(&record.vendor),
            version: non_empty(&record.version),
            description: None,
            features: record.categories,
            is_instrument: record.instrument,
            is_effect: !record.instrument && record.effect,
            has_sidechain: false,
        })
        .collect())
}

/// Wraps the project `state` with the controls' current values, and the
/// plug-in's own text for each, for the DAW's generic controls.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn encode_vst3_state(values: &[(u32, f64, String)], state: &[u8]) -> Vec<u8> {
    let values = &values[..values.len().min(MAX_STATE_VALUES)];
    let mut blob = Vec::with_capacity(9 + values.len() * 20 + state.len());
    blob.extend_from_slice(STATE_MAGIC);
    blob.extend_from_slice(&(values.len() as u32).to_le_bytes());
    for (id, value, text) in values {
        let text = crate::child_host::clip_text(text).as_bytes();
        blob.extend_from_slice(&id.to_le_bytes());
        blob.extend_from_slice(&value.to_le_bytes());
        blob.push(text.len() as u8);
        blob.extend_from_slice(text);
    }
    blob.extend_from_slice(state);
    blob
}

/// Control values and their text by parameter ID, and the project state
/// they came with.
pub(crate) type ValuesAndState<'a> = (Vec<(u32, f64, String)>, &'a [u8]);

/// Splits a helper save reply into control values and the project state.
pub(crate) fn decode_vst3_state(blob: &[u8]) -> Option<ValuesAndState<'_>> {
    let rest = blob.strip_prefix(STATE_MAGIC)?;
    let (count, mut rest) = rest.split_first_chunk::<4>()?;
    let count = u32::from_le_bytes(*count) as usize;
    if count > MAX_STATE_VALUES {
        return None;
    }
    let mut values = Vec::with_capacity(count.min(rest.len() / 13));
    for _ in 0..count {
        let (id, after) = rest.split_first_chunk::<4>()?;
        let (value, after) = after.split_first_chunk::<8>()?;
        let (&len, after) = after.split_first()?;
        let text = after.get(..usize::from(len))?;
        values.push((
            u32::from_le_bytes(*id),
            f64::from_le_bytes(*value),
            String::from_utf8_lossy(text).into_owned(),
        ));
        rest = &after[usize::from(len)..];
    }
    Some((values, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Linux folders, and VST3_PATH split the Unix way (`:`).
    #[cfg(target_os = "linux")]
    #[test]
    fn search_paths_put_vst3_path_first_then_home_and_system() {
        let paths = vst3_search_paths_from(
            Some(std::ffi::OsStr::new("/opt/a:/opt/b")),
            Some(std::ffi::OsStr::new("/home/u")),
        );
        let expected: Vec<PathBuf> = [
            "/opt/a",
            "/opt/b",
            "/home/u/.vst3",
            "/usr/lib/vst3",
            "/usr/local/lib/vst3",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(paths, expected);
    }

    #[test]
    fn scan_records_round_trip_and_skip_classes_without_a_role() {
        let records = vec![
            Vst3ScanRecord {
                class_id: "ABCDEF0123456789ABCDEF0123456789".into(),
                name: "Synth".into(),
                vendor: "Maker".into(),
                version: "1.2".into(),
                instrument: true,
                effect: false,
                categories: vec!["Instrument".into(), "Synth".into()],
            },
            Vst3ScanRecord {
                class_id: "00000000000000000000000000000001".into(),
                name: "  ".into(),
                effect: true,
                ..Default::default()
            },
            Vst3ScanRecord {
                class_id: "00000000000000000000000000000002".into(),
                name: "Analyzer".into(),
                ..Default::default()
            },
        ];
        let mut bytes = Vec::new();
        write_vst3_scan(&mut bytes, &records).unwrap();
        assert_eq!(read_vst3_scan(&mut bytes.as_slice()).unwrap(), records);
        let found = parse_vst3_scan(Path::new("/x/Synth.vst3"), &mut bytes.as_slice()).unwrap();
        assert_eq!(found.len(), 2, "a class with neither role is left out");
        assert_eq!(found[0].id, "vst3:ABCDEF0123456789ABCDEF0123456789");
        assert!(found[0].is_instrument && !found[0].is_effect);
        assert_eq!(found[0].vendor.as_deref(), Some("Maker"));
        assert_eq!(found[1].name, "00000000000000000000000000000001");
        assert!(found[1].is_effect && found[1].vendor.is_none());
    }

    #[test]
    fn state_wrapper_round_trips_and_rejects_other_blobs() {
        let long = "é".repeat(100);
        let blob = encode_vst3_state(
            &[
                (3, 0.25, "-6.0 dB".to_owned()),
                (9, 4.0, String::new()),
                (11, 0.5, long),
            ],
            b"state",
        );
        let (values, state) = decode_vst3_state(&blob).unwrap();
        assert_eq!(values[0], (3, 0.25, "-6.0 dB".to_owned()));
        assert_eq!(values[1], (9, 4.0, String::new()));
        assert_eq!(values[2].2, "é".repeat(32), "cut on a character boundary");
        assert_eq!(state, b"state");
        assert!(decode_vst3_state(b"state").is_none());
        assert!(decode_vst3_state(&blob[..12]).is_none(), "truncated table");
        assert!(decode_vst3_state(&blob[..25]).is_none(), "truncated text");
    }
}
