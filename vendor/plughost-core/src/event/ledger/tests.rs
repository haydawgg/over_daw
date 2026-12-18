use super::*;

fn midi(offset: usize, bytes: [u8; 3]) -> Event<'static> {
    Event::new(offset, EventData::Midi(bytes))
}

fn collect(events: &Events) -> Vec<(usize, usize, EventData<'_>)> {
    events
        .iter()
        .map(|event| (event.offset, event.port, event.data))
        .collect()
}

#[test]
fn a_key_pressed_twice_ends_twice_and_pedals_are_released() {
    let mut ledger = NoteLedger::new();
    ledger.record(&midi(0, [0x90, 60, 100]));
    ledger.record(&midi(1, [0x90, 60, 90]));
    ledger.record(&Event::new(2, EventData::NoteOn(Note::new(1, 62, 0.5).with_id(7))).on_port(1));
    ledger.record(&midi(3, [0xB0, 64, 127]));
    ledger.record(&midi(4, [0xB2, 66, 100]));
    // A pedal pressed again owes no second release.
    ledger.record(&midi(5, [0xB0, 64, 90]));
    assert_eq!(ledger.owed(), 5);

    let mut into = Events::for_block();
    assert_eq!(ledger.releases(9, &mut into), 0);
    assert_eq!(
        collect(&into),
        [
            (9, 0, EventData::Midi([0x80, 60, 0])),
            (9, 0, EventData::Midi([0x80, 60, 0])),
            (9, 0, EventData::Midi([0xB0, 64, 0])),
            (9, 0, EventData::Midi([0xB2, 66, 0])),
            (9, 1, EventData::NoteOff(Note::new(1, 62, 0.0))),
        ]
    );
}

#[test]
fn note_offs_end_one_press_and_all_notes_off_ends_the_channel() {
    let mut ledger = NoteLedger::new();
    ledger.record(&midi(0, [0x90, 60, 100]));
    ledger.record(&midi(0, [0x90, 60, 100]));
    ledger.record(&midi(0, [0x90, 61, 100]));
    ledger.record(&midi(0, [0x91, 62, 100]));
    // A note on with velocity 0 is a note off.
    ledger.record(&midi(1, [0x90, 60, 0]));
    assert_eq!(ledger.owed(), 3);
    ledger.record(&midi(2, [0xB0, 123, 0]));
    assert_eq!(ledger.owed(), 1);
    ledger.record(&Event::new(3, EventData::NoteOff(Note::new(1, 62, 0.0))));
    assert!(ledger.is_empty());
}

#[test]
fn a_choke_ends_its_note_and_keeps_the_room_of_a_release() {
    let mut ledger = NoteLedger::new();
    let on = Event::new(0, EventData::NoteOn(Note::new(1, 62, 0.5).with_id(7)));
    let choke = Event::new(1, EventData::Choke(Note::new(1, 62, 0.0).with_id(7)));
    let mut into = Events::for_block();
    assert!(ledger.admit(on, &mut into, 2));
    // The room left is the note's release, which a choke may take.
    assert!(ledger.admit(choke, &mut into, 2));
    assert!(ledger.is_empty());
}

#[test]
fn a_full_room_keeps_its_places_for_the_releases_owed() {
    let mut ledger = NoteLedger::new();
    let mut into = Events::for_block();
    let limit = 3;
    assert!(ledger.admit(midi(0, [0x90, 60, 100]), &mut into, limit));
    // Two places left, one of them owed: a note on needs two.
    assert!(!ledger.admit(midi(0, [0x90, 61, 100]), &mut into, limit));
    assert!(ledger.admit(midi(0, [0xC0, 3, 0]), &mut into, limit));
    // One place left, owed to the held note.
    assert!(!ledger.admit(midi(0, [0xC0, 4, 0]), &mut into, limit));
    assert!(!ledger.admit(midi(0, [0x80, 61, 0]), &mut into, limit));
    assert!(ledger.admit(midi(1, [0x80, 60, 0]), &mut into, limit));
    assert!(ledger.is_empty());
    assert_eq!(into.len(), 3);
}

#[test]
fn releases_keep_the_ledger_and_absorb_adds_another() {
    let mut first = NoteLedger::new();
    first.record(&midi(0, [0x90, 60, 100]));
    first.record(&midi(0, [0xB0, 64, 127]));
    let mut second = NoteLedger::new();
    second.record(&midi(0, [0x90, 60, 100]));
    second.record(&midi(0, [0x90, 61, 100]).on_port(3));
    second.record(&midi(0, [0xB0, 64, 127]));
    let mut into = Events::for_block();
    assert_eq!(first.releases(0, &mut into), 0);
    assert_eq!((into.len(), first.owed()), (2, 2));
    first.absorb(&mut second);
    assert!(second.is_empty());
    // The pedal held in both owes one release.
    assert_eq!(first.owed(), 4);
    let mut into = Events::for_block();
    first.releases(0, &mut into);
    assert_eq!(
        collect(&into),
        [
            (0, 0, EventData::Midi([0x80, 60, 0])),
            (0, 0, EventData::Midi([0x80, 60, 0])),
            (0, 0, EventData::Midi([0xB0, 64, 0])),
            (0, 3, EventData::Midi([0x80, 61, 0])),
        ]
    );
}
