//! Reproduce MIDI edit-to-play preparation cost without an audio device.
//! cargo run --locked --release -p daw-core --example midi_prepare_bench -- dense 25
use std::hint::black_box;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use daw_core::{
    MidiControlKind, MidiControlPoint, MidiNote, PreparedSequence, Project, SequenceData,
};

const BAR: u64 = 3_840;

fn fixture(kind: &str) -> Project {
    let (tracks, clips, notes, controls, repeats) = match kind {
        "song" => (24, 12, 32, 24, 1),
        "dense" => (32, 4, 64, 80, 12),
        "long-loop" => (1, 1, 56, 112, 2_048),
        _ => panic!("use song, dense, or long-loop"),
    };
    let mut project = Project::default();
    project.tracks.clear();
    let mut uid = 100_000;
    for t in 0..tracks {
        let id = project.add_track(format!("Keys {t}")).expect("track");
        for block in 0..clips {
            let offset = block * BAR * repeats + (t % 4) * 120;
            let clip_id = project
                .add_clip(id, "Pattern", offset, BAR * repeats - (block % 3) * 96)
                .expect("clip");
            let clip = project
                .track_mut(id)
                .expect("track")
                .clips
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .expect("clip");
            clip.looped = repeats > 1;
            clip.loop_length_ticks = (repeats > 1).then_some(BAR);
            for n in 0..notes {
                uid += 1;
                clip.notes.push(MidiNote {
                    id: uid,
                    start_tick: n * BAR / notes,
                    duration_ticks: 90 + (n % 8) * 31,
                    pitch: (38 + (n * 7 + t) % 48) as u8,
                    velocity: (68 + (n * 7 + block * 11) % 50) as u8,
                    channel: (t % 4 != 0).then_some(((n + t) % 15 + 1) as u8),
                });
            }
            for p in 0..controls {
                uid += 1;
                let kind = match p % 13 {
                    0 => MidiControlKind::ControlChange(0),
                    1 => MidiControlKind::ControlChange(32),
                    2 => MidiControlKind::ProgramChange,
                    3 => MidiControlKind::PitchBend,
                    4 => MidiControlKind::ChannelPressure,
                    5 => MidiControlKind::PolyPressure(60),
                    _ => MidiControlKind::ControlChange([1, 7, 10, 11, 64][(p as usize / 3) % 5]),
                };
                clip.control_events.push(MidiControlPoint {
                    id: uid,
                    tick: p * BAR / controls,
                    kind,
                    value: kind.clamp_value(((p * 197 + t * 17 + block * 3) % 150) as i16 - 12),
                    channel: (p % 4 != 0).then_some(((p / 3 + t) % 15 + 1) as u8),
                });
            }
        }
    }
    project
        .validate_loop_budgets()
        .expect("fixture within budgets");
    project
}

// Stable FNV-1a written through JSON serialization, so we hash exact event
// order/values without allocating a second schedule or a large JSON string.
struct Digest(u64);

impl Digest {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Write for Digest {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn verify(fixture: &Project) {
    let mut prepared = PreparedSequence::new(fixture.compile_sequence());
    let mut digest = Digest::new();
    serde_json::to_writer(&mut digest, &prepared.sequence).expect("sequence digest");
    let controls = &prepared.sequence.control_events;
    for segment in 0..=12 {
        let before = segment * controls.len() / 12;
        prepared
            .controls
            .visit_latest_before(controls, before, None, |event| {
                serde_json::to_writer(&mut digest, &event).expect("controller chase digest");
            });
    }
    let notes = &prepared.sequence.events;
    for segment in 0..12 {
        let tick = notes[segment * notes.len() / 12].tick;
        prepared
            .notes
            .visit(tick, tick.saturating_add(BAR), |event, end| {
                serde_json::to_writer(&mut digest, &(event, end)).expect("note chase digest");
            });
    }
    println!(
        "notes={} controls={} digest={:016x}",
        notes.len(),
        controls.len(),
        digest.0
    );
}

fn report(label: &str, times: &mut [Duration]) {
    times.sort_unstable();
    let to_ms = |time: Duration| time.as_secs_f64() * 1_000.;
    let p95 = (times.len() * 95).div_ceil(100) - 1;
    println!(
        "{label:9} median={:8.3} ms p95={:8.3} ms",
        to_ms(times[(times.len() - 1) / 2]),
        to_ms(times[p95])
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    let kind = args.next().unwrap_or_else(|| "dense".into());
    let samples: usize = args.next().and_then(|arg| arg.parse().ok()).unwrap_or(25);
    assert!(samples > 0);
    let fixture = fixture(&kind);
    let mut validate = Vec::with_capacity(samples);
    let mut compile = Vec::with_capacity(samples);
    let mut index = Vec::with_capacity(samples);
    let mut total = Vec::with_capacity(samples);
    let mut note_queries = Vec::with_capacity(samples);

    for i in 0..samples + 5 {
        let start = Instant::now();
        black_box(&fixture)
            .validate_loop_budgets()
            .expect("budgets");
        let validated = Instant::now();
        let events: SequenceData = fixture.compile_sequence();
        let compiled = Instant::now();
        let prepared = PreparedSequence::new(events);
        black_box(&prepared);
        let indexed = Instant::now();
        let events = &prepared.sequence.events;
        let mut found = 0_u64;
        for cursor in 0..31 {
            let tick = events[cursor * events.len() / 31].tick;
            prepared.notes.visit(
                tick.saturating_sub(1),
                tick.saturating_add(2),
                |event, end| {
                    found = found.wrapping_add(event.note_id ^ end);
                },
            );
        }
        black_box(found);
        let queried = Instant::now();
        if i >= 5 {
            validate.push(validated - start);
            compile.push(compiled - validated);
            index.push(indexed - compiled);
            total.push(indexed - start);
            note_queries.push(queried - indexed);
        }
    }
    println!("{kind} {samples} measured iterations (5 warmups)");
    report("validate", &mut validate);
    report("compile", &mut compile);
    report("index", &mut index);
    report("total", &mut total);
    report("31 seeks", &mut note_queries);
    verify(&fixture);
}
