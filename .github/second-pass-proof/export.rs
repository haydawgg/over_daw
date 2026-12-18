use daw_core::{Project, PPQ, export_project_to_midi_file, import_midi_file};
use std::path::PathBuf;
fn main() {
    let dir = PathBuf::from(std::env::var_os("PROOF_DIR").unwrap());
    let mut p = Project::default();
    p.tracks.clear();
    p.name = "Four-bar arrangement".into();
    let bar = 4 * u64::from(PPQ);
    for (name, note, onsets) in [
        ("Kick phrase", 36, vec![0]),
        ("Chord answer", 60, vec![bar, bar + 960]),
        ("Pulse reference", 72, vec![0, bar, 2*bar, 3*bar, 4*bar - 240]),
    ] {
        let t = p.add_track(name).unwrap();
        let c = p.add_clip(t, "Four bars", 0, 4*bar).unwrap();
        for st in onsets { p.add_note(t, c, note, 96, st, 240).unwrap(); }
    }
    let path = dir.join("Sparse four-bar song.mid");
    export_project_to_midi_file(&p, &path).unwrap();
    let imported = import_midi_file(&path).unwrap();
    for t in &imported.tracks { println!("{}: {} ticks, {} notes",t.name,t.length_ticks,t.notes.len()); }
    let mut blank = Project::default();
    blank.tracks.clear();
    blank.name = "MIDI round-trip".into();
    blank.add_track("Guide").unwrap();
    blank.save_to_file(&dir.join("blank.overdaw.json")).unwrap();
}
