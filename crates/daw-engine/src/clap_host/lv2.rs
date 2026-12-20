//! LV2 on Linux, DAW side (phase 1, see `docs/linux-plugins.md`): search
//! paths, bundle filtering, scan records, classification and the saved
//! state format. Plug-in code and lilv only ever run in
//! `overdaw-plugin-host` (`crate::lv2_host`); nothing here loads a plug-in.

use super::*;
use std::ffi::OsStr;
use std::io::{Read, Write};

use crate::child_host::{read_str, read_u32, write_str, write_u32};

/// Prefix of the stable plug-in ID: `lv2:<plugin URI>`.
pub const LV2_ID_PREFIX: &str = "lv2:";

const LV2_CORE: &str = "http://lv2plug.in/ns/lv2core#";
const SCAN_FORMAT_VERSION: u32 = 1;
const MAX_SCAN_RECORDS: usize = 1 << 14;
const MAX_SCAN_CLASSES: usize = 64;
/// A manifest larger than this is not read when filtering bundles.
const MAX_MANIFEST_BYTES: u64 = 8 << 20;

/// Saved LV2 state: magic, format version, a port-value table, then the
/// lilv state as Turtle. The table lets the DAW refresh its generic
/// controls from a save without parsing Turtle.
const STATE_MAGIC: &[u8; 5] = b"ODLV2";
const STATE_VERSION: u8 = 1;

/// Whether `plugin_id` names an LV2 plug-in.
#[must_use]
pub fn is_lv2_plugin_id(plugin_id: &str) -> bool {
    plugin_id.starts_with(LV2_ID_PREFIX)
}

/// Whether `path` is an LV2 bundle directory this build can host.
#[must_use]
pub fn is_lv2_bundle(path: &Path) -> bool {
    cfg!(lv2_host)
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lv2"))
        && path.is_dir()
}

/// LV2 search directories: every `LV2_PATH` entry, then the standard ones.
#[must_use]
pub fn default_lv2_search_paths() -> Vec<PathBuf> {
    lv2_search_paths_from(
        std::env::var_os("LV2_PATH").as_deref(),
        std::env::var_os("HOME").as_deref(),
        debian_multiarch(),
    )
}

/// Debian/Ubuntu multiarch directory name for this build's target.
fn debian_multiarch() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("x86_64-linux-gnu"),
        "aarch64" => Some("aarch64-linux-gnu"),
        "x86" => Some("i386-linux-gnu"),
        "arm" => Some("arm-linux-gnueabihf"),
        "riscv64" => Some("riscv64-linux-gnu"),
        "powerpc64" => Some("powerpc64le-linux-gnu"),
        _ => None,
    }
}

pub(super) fn lv2_search_paths_from(
    lv2_path: Option<&OsStr>,
    home: Option<&OsStr>,
    multiarch: Option<&str>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut push = |path: PathBuf| {
        if !path.as_os_str().is_empty() && !paths.contains(&path) {
            paths.push(path);
        }
    };
    if let Some(list) = lv2_path {
        std::env::split_paths(list).for_each(&mut push);
    }
    if let Some(home) = home.filter(|home| !home.is_empty()) {
        push(Path::new(home).join(".lv2"));
    }
    for prefix in ["/usr/local", "/usr"] {
        push(Path::new(prefix).join("lib/lv2"));
        push(Path::new(prefix).join("lib64/lv2"));
        if let Some(triplet) = multiarch {
            push(Path::new(prefix).join("lib").join(triplet).join("lv2"));
        }
    }
    paths
}

/// Whether a bundle's `manifest.ttl` declares at least one `lv2:Plugin`.
/// Specification bundles (`atom.lv2`, `core.lv2`, ...) sit in the same
/// folders and declare none. A prefix-aware text scan, not a Turtle parser.
#[must_use]
pub fn lv2_manifest_declares_plugin(manifest: &str) -> bool {
    let full = format!("<{LV2_CORE}Plugin>");
    if manifest.contains(&full) {
        return true;
    }
    // Every prefix bound to the LV2 core namespace (`lv2:` by convention).
    let mut prefixes = Vec::new();
    for line in manifest.lines() {
        let line = line.trim_start();
        let rest = if let Some(rest) = line.strip_prefix("@prefix") {
            rest
        } else if line
            .get(..6)
            .is_some_and(|word| word.eq_ignore_ascii_case("prefix"))
        {
            &line[6..]
        } else {
            continue;
        };
        let Some((name, iri)) = rest.split_once(':') else {
            continue;
        };
        if iri.trim_start().starts_with(&format!("<{LV2_CORE}>")) {
            prefixes.push(name.trim().to_owned());
        }
    }
    prefixes.iter().any(|prefix| {
        let token = format!("{prefix}:Plugin");
        manifest.match_indices(&token).any(|(at, _)| {
            let before = manifest[..at].chars().next_back();
            let after = manifest[at + token.len()..].chars().next();
            let name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.');
            !before.is_some_and(name_char)
                && !after.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
        })
    })
}

/// Whether `bundle` holds plug-ins (see [`lv2_manifest_declares_plugin`]).
pub(super) fn lv2_bundle_has_plugins(bundle: &Path) -> bool {
    let manifest = bundle.join("manifest.ttl");
    let Ok(file) = fs::File::open(&manifest) else {
        return false;
    };
    let mut text = String::new();
    file.take(MAX_MANIFEST_BYTES)
        .read_to_string(&mut text)
        .is_ok()
        && lv2_manifest_declares_plugin(&text)
}

/// One plug-in as `overdaw-plugin-host --scan-lv2` reports it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lv2ScanRecord {
    pub uri: String,
    pub name: String,
    pub author: Option<String>,
    /// Class URIs (`rdf:type` and the lilv class).
    pub classes: Vec<String>,
    pub audio_inputs: u32,
    pub audio_outputs: u32,
    pub midi_input: bool,
}

#[cfg_attr(not(lv2_host), allow(dead_code))]
pub(crate) fn write_lv2_scan(
    out: &mut impl Write,
    records: &[Lv2ScanRecord],
) -> std::io::Result<()> {
    write_u32(out, SCAN_FORMAT_VERSION)?;
    let records = &records[..records.len().min(MAX_SCAN_RECORDS)];
    write_u32(out, records.len() as u32)?;
    for record in records {
        write_str(out, &record.uri)?;
        write_str(out, &record.name)?;
        write_str(out, record.author.as_deref().unwrap_or_default())?;
        let classes = &record.classes[..record.classes.len().min(MAX_SCAN_CLASSES)];
        write_u32(out, classes.len() as u32)?;
        for class in classes {
            write_str(out, class)?;
        }
        write_u32(out, record.audio_inputs)?;
        write_u32(out, record.audio_outputs)?;
        out.write_all(&[u8::from(record.midi_input)])?;
    }
    Ok(())
}

fn bad_data(message: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

pub(crate) fn read_lv2_scan(input: &mut impl Read) -> std::io::Result<Vec<Lv2ScanRecord>> {
    if read_u32(input)? != SCAN_FORMAT_VERSION {
        return Err(bad_data("unknown LV2 scan format"));
    }
    let count = read_u32(input)? as usize;
    if count > MAX_SCAN_RECORDS {
        return Err(bad_data("too many LV2 scan records"));
    }
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        let uri = read_str(input)?;
        let name = read_str(input)?;
        let author = Some(read_str(input)?).filter(|a| !a.trim().is_empty());
        let class_count = read_u32(input)? as usize;
        if class_count > MAX_SCAN_CLASSES {
            return Err(bad_data("too many LV2 classes"));
        }
        let classes = (0..class_count)
            .map(|_| read_str(input))
            .collect::<std::io::Result<_>>()?;
        let audio_inputs = read_u32(input)?;
        let audio_outputs = read_u32(input)?;
        let mut midi = [0_u8; 1];
        input.read_exact(&mut midi)?;
        records.push(Lv2ScanRecord {
            uri,
            name,
            author,
            classes,
            audio_inputs,
            audio_outputs,
            midi_input: midi[0] != 0,
        });
    }
    Ok(records)
}

/// Parses a scan reply into browser entries for `bundle`. Plug-ins that
/// are neither an instrument nor an effect are left out.
pub(crate) fn parse_lv2_scan(
    bundle: &Path,
    input: &mut impl Read,
) -> std::io::Result<Vec<DiscoveredClapPlugin>> {
    Ok(read_lv2_scan(input)?
        .iter()
        .filter_map(|record| lv2_discovered(bundle, record))
        .collect())
}

/// `(is_instrument, is_effect)`, or `None` for plug-ins the DAW cannot use
/// in an instrument or insert slot (analysers, MIDI-only, CV-only).
pub(super) fn lv2_roles(record: &Lv2ScanRecord) -> Option<(bool, bool)> {
    if record.audio_outputs == 0 || record.uri.trim().is_empty() {
        return None;
    }
    let instrument_class = record
        .classes
        .iter()
        .any(|class| class.strip_prefix(LV2_CORE) == Some("InstrumentPlugin"));
    let instrument = instrument_class || (record.audio_inputs == 0 && record.midi_input);
    let effect = !instrument && record.audio_inputs > 0;
    (instrument || effect).then_some((instrument, effect))
}

/// Browser search features from LV2 classes (`lv2:DelayPlugin` → `delay`,
/// `lv2:ParaEQPlugin` → `para-eq`), plus `instrument` or `audio-effect`.
pub(super) fn lv2_features(classes: &[String], instrument: bool, effect: bool) -> Vec<String> {
    let mut features = Vec::new();
    let mut push = |feature: String| {
        if !feature.is_empty() && !features.contains(&feature) {
            features.push(feature);
        }
    };
    if instrument {
        push("instrument".to_owned());
    }
    if effect {
        push("audio-effect".to_owned());
    }
    for class in classes {
        let Some(name) = class.strip_prefix(LV2_CORE) else {
            continue;
        };
        let name = name.strip_suffix("Plugin").unwrap_or(name);
        if name.is_empty() || name == "Instrument" {
            continue;
        }
        // CamelCase to kebab-case, keeping acronyms together (EQ, MIDI).
        let mut feature = String::new();
        let chars: Vec<char> = name.chars().collect();
        for (i, &c) in chars.iter().enumerate() {
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            let prev_lower = i > 0 && chars[i - 1].is_lowercase();
            if i > 0 && c.is_uppercase() && (prev_lower || next_lower) {
                feature.push('-');
            }
            feature.extend(c.to_lowercase());
        }
        push(feature);
    }
    features
}

pub(super) fn lv2_discovered(
    bundle: &Path,
    record: &Lv2ScanRecord,
) -> Option<DiscoveredClapPlugin> {
    let (is_instrument, is_effect) = lv2_roles(record)?;
    let name = Some(record.name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or(&record.uri)
        .to_owned();
    Some(DiscoveredClapPlugin {
        path: bundle.to_path_buf(),
        id: format!("{LV2_ID_PREFIX}{}", record.uri),
        name,
        vendor: record.author.clone(),
        version: None,
        description: None,
        features: lv2_features(&record.classes, is_instrument, is_effect),
        is_instrument,
        is_effect,
        has_sidechain: false,
    })
}

/// Packs port values and lilv's Turtle state into one project blob.
#[cfg_attr(not(lv2_host), allow(dead_code))]
pub(crate) fn encode_lv2_state(values: &[(u32, f32)], turtle: &str) -> Vec<u8> {
    let mut blob = Vec::with_capacity(16 + values.len() * 8 + turtle.len());
    blob.extend_from_slice(STATE_MAGIC);
    blob.push(STATE_VERSION);
    blob.extend_from_slice(&(values.len() as u32).to_le_bytes());
    for (index, value) in values {
        blob.extend_from_slice(&index.to_le_bytes());
        blob.extend_from_slice(&value.to_le_bytes());
    }
    blob.extend_from_slice(&(turtle.len() as u32).to_le_bytes());
    blob.extend_from_slice(turtle.as_bytes());
    blob
}

/// Inverse of [`encode_lv2_state`]: `(port values, Turtle)`. `None` when
/// `blob` is not in this format or is damaged.
pub(crate) fn decode_lv2_state(blob: &[u8]) -> Option<(Vec<(u32, f32)>, &str)> {
    let rest = blob.strip_prefix(STATE_MAGIC.as_slice())?;
    let (&version, rest) = rest.split_first()?;
    if version != STATE_VERSION {
        return None;
    }
    let take_u32 = |bytes: &[u8]| -> Option<(u32, usize)> {
        Some((u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?), 4))
    };
    let (count, _) = take_u32(rest)?;
    let mut rest = &rest[4..];
    let table = (count as usize).checked_mul(8)?;
    if rest.len() < table {
        return None;
    }
    let values = rest[..table]
        .as_chunks::<8>()
        .0
        .iter()
        .map(|entry| {
            let index = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
            let value = f32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
            (index, value)
        })
        .collect();
    rest = &rest[table..];
    let (len, _) = take_u32(rest)?;
    let turtle = rest.get(4..4 + len as usize)?;
    if rest.len() != 4 + len as usize {
        return None;
    }
    Some((values, std::str::from_utf8(turtle).ok()?))
}

/// The MIDI bytes for one transported event (`len` of the 3 bytes used),
/// on its own channel or `default_channel`. `None` for non-MIDI events.
#[cfg_attr(not(any(lv2_host, target_os = "linux")), allow(dead_code))]
pub(crate) fn lv2_midi_bytes(
    event: &crate::plugin_isolation::IsolationEvent,
    default_channel: u8,
) -> Option<([u8; 3], usize)> {
    use crate::plugin_isolation::{
        EVENT_CC, EVENT_CHANNEL_PRESSURE, EVENT_NOTE_OFF, EVENT_NOTE_ON, EVENT_PITCH_BEND,
        EVENT_POLY_PRESSURE, EVENT_PROGRAM_CHANGE,
    };
    let channel = event.channel.unwrap_or(default_channel) & 0x0F;
    let data = |value: u32| value.min(127) as u8;
    Some(match event.kind {
        // Velocity 0 would read as a note-off.
        EVENT_NOTE_ON => ([0x90 | channel, data(event.a), data(event.b).max(1)], 3),
        EVENT_NOTE_OFF => ([0x80 | channel, data(event.a), 64], 3),
        EVENT_CC => ([0xB0 | channel, data(event.a), data(event.b)], 3),
        EVENT_PITCH_BEND => {
            let bend = (event.a as i32).clamp(-8192, 8191) + 8192;
            ([0xE0 | channel, (bend & 0x7F) as u8, (bend >> 7) as u8], 3)
        }
        EVENT_PROGRAM_CHANGE => ([0xC0 | channel, data(event.a), 0], 2),
        EVENT_CHANNEL_PRESSURE => ([0xD0 | channel, data(event.b), 0], 2),
        EVENT_POLY_PRESSURE => ([0xA0 | channel, data(event.a), data(event.b)], 3),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_isolation::{
        EVENT_CHANNEL_PRESSURE, EVENT_NOTE_OFF, EVENT_NOTE_ON, EVENT_PARAM, EVENT_PITCH_BEND,
        IsolationEvent,
    };

    #[test]
    fn search_paths_put_lv2_path_first_then_standard_and_multiarch_dirs() {
        let list = std::env::join_paths(["/opt/a/lv2", "", "/opt/b/lv2", "/opt/a/lv2"]).unwrap();
        let paths = lv2_search_paths_from(
            Some(&list),
            Some(OsStr::new("/home/me")),
            Some("x86_64-linux-gnu"),
        );
        let expected: Vec<PathBuf> = [
            "/opt/a/lv2",
            "/opt/b/lv2",
            "/home/me/.lv2",
            "/usr/local/lib/lv2",
            "/usr/local/lib64/lv2",
            "/usr/local/lib/x86_64-linux-gnu/lv2",
            "/usr/lib/lv2",
            "/usr/lib64/lv2",
            "/usr/lib/x86_64-linux-gnu/lv2",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(paths, expected);

        let bare = lv2_search_paths_from(None, None, None);
        assert_eq!(bare.first(), Some(&PathBuf::from("/usr/local/lib/lv2")));
        assert!(bare.iter().all(|p| !p.ends_with(".lv2")));
    }

    #[test]
    fn manifest_filter_finds_plugins_and_skips_specifications() {
        let plugin = "@prefix lv2:  <http://lv2plug.in/ns/lv2core#> .\n\
                      @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
                      <urn:x:amp> a lv2:Plugin ;\n    rdfs:seeAlso <amp.ttl> .\n";
        assert!(lv2_manifest_declares_plugin(plugin));

        let other_prefix = "@prefix core: <http://lv2plug.in/ns/lv2core#> .\n\
                            <urn:x> a core:Plugin, core:InstrumentPlugin .";
        assert!(lv2_manifest_declares_plugin(other_prefix));

        let sparql_prefix = "PREFIX lv2: <http://lv2plug.in/ns/lv2core#>\n<urn:x> a lv2:Plugin .";
        assert!(lv2_manifest_declares_plugin(sparql_prefix));

        let full_iri = "<urn:x> a <http://lv2plug.in/ns/lv2core#Plugin> .";
        assert!(lv2_manifest_declares_plugin(full_iri));

        // Specification bundles, and look-alike names, are not plug-ins.
        let spec = "@prefix lv2:  <http://lv2plug.in/ns/lv2core#> .\n\
                    <http://lv2plug.in/ns/ext/atom> a lv2:Specification ;\n\
                    lv2:minorVersion 2 .";
        assert!(!lv2_manifest_declares_plugin(spec));
        let lookalike = "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
                         @prefix x: <urn:other#> .\n\
                         <urn:y> a x:Plugin, lv2:PluginBase ; mylv2:Plugin 1 .";
        assert!(!lv2_manifest_declares_plugin(lookalike));
        let unbound = "<urn:y> a lv2:Plugin .";
        assert!(!lv2_manifest_declares_plugin(unbound));
    }

    #[test]
    fn bundle_filter_reads_the_manifest_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let plugin = dir.path().join("amp.lv2");
        let spec = dir.path().join("atom.lv2");
        let empty = dir.path().join("empty.lv2");
        for bundle in [&plugin, &spec, &empty] {
            fs::create_dir(bundle).unwrap();
        }
        fs::write(
            plugin.join("manifest.ttl"),
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n<urn:a> a lv2:Plugin .",
        )
        .unwrap();
        fs::write(
            spec.join("manifest.ttl"),
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n<urn:s> a lv2:Specification .",
        )
        .unwrap();
        assert!(lv2_bundle_has_plugins(&plugin));
        assert!(!lv2_bundle_has_plugins(&spec));
        assert!(!lv2_bundle_has_plugins(&empty));
        assert_eq!(is_lv2_bundle(&plugin), cfg!(lv2_host));
        assert!(!is_lv2_bundle(&plugin.join("manifest.ttl")));
    }

    fn record(classes: &[&str], inputs: u32, outputs: u32, midi: bool) -> Lv2ScanRecord {
        Lv2ScanRecord {
            uri: "urn:test:plugin".to_owned(),
            name: "Test".to_owned(),
            author: None,
            classes: classes.iter().map(|c| format!("{LV2_CORE}{c}")).collect(),
            audio_inputs: inputs,
            audio_outputs: outputs,
            midi_input: midi,
        }
    }

    #[test]
    fn classification_marks_instruments_and_effects() {
        // Declared instruments, even with an audio input (vocoder synths).
        assert_eq!(
            lv2_roles(&record(&["InstrumentPlugin"], 0, 2, true)),
            Some((true, false))
        );
        assert_eq!(
            lv2_roles(&record(&["InstrumentPlugin"], 2, 2, true)),
            Some((true, false))
        );
        // Undeclared: MIDI in, audio out, no audio in.
        assert_eq!(
            lv2_roles(&record(&["Plugin"], 0, 1, true)),
            Some((true, false))
        );
        // Effects, including MIDI-controlled ones.
        assert_eq!(
            lv2_roles(&record(&["DelayPlugin"], 2, 2, false)),
            Some((false, true))
        );
        assert_eq!(
            lv2_roles(&record(&["FilterPlugin"], 1, 1, true)),
            Some((false, true))
        );
        // Unusable: no audio out, or no audio in and no MIDI.
        assert_eq!(lv2_roles(&record(&["AnalyserPlugin"], 2, 0, false)), None);
        assert_eq!(lv2_roles(&record(&["OscillatorPlugin"], 0, 2, false)), None);
        assert_eq!(lv2_roles(&record(&["MIDIPlugin"], 0, 0, true)), None);
    }

    #[test]
    fn features_come_from_class_names() {
        let classes: Vec<String> = ["DelayPlugin", "ParaEQPlugin", "MIDIPlugin", "Plugin"]
            .iter()
            .map(|c| format!("{LV2_CORE}{c}"))
            .chain(["urn:other#ThingPlugin".to_owned()])
            .collect();
        assert_eq!(
            lv2_features(&classes, false, true),
            ["audio-effect", "delay", "para-eq", "midi"]
        );
        let synth = [format!("{LV2_CORE}InstrumentPlugin")];
        assert_eq!(lv2_features(&synth, true, false), ["instrument"]);
    }

    #[test]
    fn scan_records_round_trip_and_become_browser_entries() {
        let records = vec![
            Lv2ScanRecord {
                uri: "http://example.org/synth".to_owned(),
                name: "Synth".to_owned(),
                author: Some("Someone".to_owned()),
                classes: vec![format!("{LV2_CORE}InstrumentPlugin")],
                audio_inputs: 0,
                audio_outputs: 2,
                midi_input: true,
            },
            Lv2ScanRecord {
                uri: "http://example.org/meter".to_owned(),
                name: "Meter".to_owned(),
                author: None,
                classes: vec![format!("{LV2_CORE}AnalyserPlugin")],
                audio_inputs: 2,
                audio_outputs: 0,
                midi_input: false,
            },
            Lv2ScanRecord {
                uri: "http://example.org/delay".to_owned(),
                name: "  ".to_owned(),
                author: None,
                classes: vec![format!("{LV2_CORE}DelayPlugin")],
                audio_inputs: 2,
                audio_outputs: 2,
                midi_input: false,
            },
        ];
        let mut bytes = Vec::new();
        write_lv2_scan(&mut bytes, &records).unwrap();
        assert_eq!(
            read_lv2_scan(&mut std::io::Cursor::new(&bytes)).unwrap(),
            records
        );

        let bundle = Path::new("/usr/lib/lv2/example.lv2");
        let found = parse_lv2_scan(bundle, &mut std::io::Cursor::new(&bytes)).unwrap();
        assert_eq!(found.len(), 2, "the analyser has no audio output");
        assert_eq!(found[0].id, "lv2:http://example.org/synth");
        assert_eq!(found[0].path, bundle);
        assert_eq!(found[0].vendor.as_deref(), Some("Someone"));
        assert!(found[0].is_instrument && !found[0].is_effect);
        assert_eq!(
            found[1].name, "http://example.org/delay",
            "blank names fall back to the URI"
        );
        assert!(found[1].is_effect && !found[1].is_instrument);
        assert_eq!(found[1].format_name(), "LV2");

        // Truncated or foreign replies are errors, not empty successes.
        assert!(read_lv2_scan(&mut std::io::Cursor::new(&bytes[..bytes.len() - 1])).is_err());
        assert!(read_lv2_scan(&mut std::io::Cursor::new(b"nope")).is_err());
    }

    #[test]
    fn state_blob_round_trips_and_rejects_damage() {
        let values = vec![(3, 0.5_f32), (7, -12.0)];
        let turtle = "@prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n<urn:s> a pset:Preset .";
        let blob = encode_lv2_state(&values, turtle);
        assert_eq!(decode_lv2_state(&blob), Some((values, turtle)));
        assert_eq!(decode_lv2_state(&blob[..blob.len() - 1]), None);
        let mut longer = blob.clone();
        longer.push(0);
        assert_eq!(decode_lv2_state(&longer), None);
        assert_eq!(decode_lv2_state(turtle.as_bytes()), None);
        assert_eq!(
            decode_lv2_state(&encode_lv2_state(&[], "")),
            Some((Vec::new(), ""))
        );
    }

    #[test]
    fn transported_events_map_to_midi_bytes() {
        let event = |kind, a, b, channel| IsolationEvent {
            kind,
            a,
            b,
            channel,
            ..IsolationEvent::default()
        };
        assert_eq!(
            lv2_midi_bytes(&event(EVENT_NOTE_ON, 60, 100, Some(2)), 0),
            Some(([0x92, 60, 100], 3))
        );
        assert_eq!(
            lv2_midi_bytes(&event(EVENT_NOTE_ON, 300, 0, None), 5),
            Some(([0x95, 127, 1], 3)),
            "out-of-range data is clamped and velocity 0 is not a note-off"
        );
        assert_eq!(
            lv2_midi_bytes(&event(EVENT_NOTE_OFF, 60, 0, None), 0),
            Some(([0x80, 60, 64], 3))
        );
        assert_eq!(
            lv2_midi_bytes(&event(EVENT_PITCH_BEND, (-8192_i32) as u32, 0, None), 0),
            Some(([0xE0, 0, 0], 3))
        );
        assert_eq!(
            lv2_midi_bytes(&event(EVENT_PITCH_BEND, 0, 0, Some(1)), 0),
            Some(([0xE1, 0, 0x40], 3))
        );
        assert_eq!(
            lv2_midi_bytes(
                &event(
                    crate::plugin_isolation::EVENT_PROGRAM_CHANGE,
                    42,
                    0,
                    Some(3)
                ),
                0
            ),
            Some(([0xc3, 42, 0], 2))
        );
        assert_eq!(
            lv2_midi_bytes(&event(EVENT_CHANNEL_PRESSURE, 0, 90, None), 0),
            Some(([0xD0, 90, 0], 2))
        );
        assert_eq!(lv2_midi_bytes(&event(EVENT_PARAM, 1, 0, None), 0), None);
    }
}
