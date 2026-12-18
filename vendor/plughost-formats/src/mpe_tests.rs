use super::*;

const TUNING: Gestures = Gestures {
    x: Some(ExpressionKind::Tuning),
    y: Some(ExpressionKind::Brightness),
    pressure: Some(ExpressionKind::Pressure),
};

fn convert(
    mpe: &mut Mpe,
    gestures: &[Gestures; CHANNELS],
    event: Event<'_>,
) -> Option<Vec<Event<'static>>> {
    let mut out = Vec::new();
    mpe.convert(&event, gestures, &mut out).then_some(out)
}

fn on(id: u32, channel: u8, key: u8) -> Event<'static> {
    Event::new(
        0,
        EventData::NoteOn(Note::new(channel, key, 100.0 / 127.0).with_id(id)),
    )
}

fn expression(id: u32, channel: u8, key: u8, kind: ExpressionKind, value: f64) -> Event<'static> {
    Event::new(
        0,
        EventData::Expression(NoteExpression::new(channel, key, kind, value).with_id(id)),
    )
}

fn bend(channel: u8, value: u16) -> Event<'static> {
    Event::midi(
        0,
        [0xE0 | channel, (value & 0x7F) as u8, (value >> 7) as u8],
    )
}

#[test]
fn notes_of_the_lower_zone_get_ids_and_their_bends_become_their_tunings() {
    let (mut mpe, gestures) = (Mpe::new(), [TUNING; CHANNELS]);
    assert_eq!(
        convert(&mut mpe, &gestures, Event::note_on(0, 1, 60, 100)),
        Some(vec![on(1, 1, 60)])
    );
    assert_eq!(
        convert(&mut mpe, &gestures, Event::note_on(0, 2, 64, 100)),
        Some(vec![on(2, 2, 64)])
    );
    // A quarter of the 48 semitones up on one note, down on the other.
    assert_eq!(
        convert(&mut mpe, &gestures, bend(1, 8192 + 2048)),
        Some(vec![expression(1, 1, 60, ExpressionKind::Tuning, 12.0)])
    );
    assert_eq!(
        convert(&mut mpe, &gestures, bend(2, 8192 - 2048)),
        Some(vec![expression(2, 2, 64, ExpressionKind::Tuning, -12.0)])
    );
    // The manager's bend of 2 semitones adds to each note's.
    assert_eq!(
        convert(&mut mpe, &gestures, bend(0, 8192 + 4096)),
        Some(vec![
            expression(1, 1, 60, ExpressionKind::Tuning, 13.0),
            expression(2, 2, 64, ExpressionKind::Tuning, -11.0),
        ])
    );
    let off = convert(&mut mpe, &gestures, Event::note_off(0, 1, 60, 0)).unwrap();
    assert_eq!(
        off,
        [Event::new(
            0,
            EventData::NoteOff(Note::new(1, 60, 0.0).with_id(1))
        )]
    );
    // The first channel is the manager's and the notes on it are as they were.
    assert_eq!(
        convert(&mut mpe, &gestures, Event::note_on(0, 0, 60, 100)),
        None
    );
}

#[test]
fn a_bend_cc74_and_pressure_before_a_note_are_its_expressions_from_its_start() {
    let (mut mpe, gestures) = (Mpe::new(), [TUNING; CHANNELS]);
    for event in [
        bend(3, 8192 + 1024),
        Event::control_change(0, 3, 74, 0),
        Event::midi(0, [0xD3, 127, 0]),
    ] {
        assert_eq!(convert(&mut mpe, &gestures, event), Some(vec![]));
    }
    assert_eq!(
        convert(&mut mpe, &gestures, Event::note_on(0, 3, 60, 100)),
        Some(vec![
            on(1, 3, 60),
            expression(1, 3, 60, ExpressionKind::Tuning, 6.0),
            expression(1, 3, 60, ExpressionKind::Brightness, 0.0),
            expression(1, 3, 60, ExpressionKind::Pressure, 1.0),
        ])
    );
}

#[test]
fn a_manager_s_bend_tunes_only_and_stays_midi_when_no_member_tunes() {
    let mut gestures = [TUNING; CHANNELS];
    for member in &mut gestures {
        member.x = Some(ExpressionKind::Brightness);
    }
    let mut mpe = Mpe::new();
    convert(&mut mpe, &gestures, Event::note_on(0, 1, 60, 100));
    assert_eq!(convert(&mut mpe, &gestures, bend(0, 16383)), None);
    assert_eq!(
        convert(&mut mpe, &gestures, bend(1, 16383)),
        Some(vec![expression(1, 1, 60, ExpressionKind::Brightness, 1.0)])
    );
}

#[test]
fn pressure_and_cc74_become_the_expressions_they_map_to_and_unmapped_gestures_stay_midi() {
    let mut gestures = [TUNING; CHANNELS];
    gestures[1].y = None;
    let mut mpe = Mpe::new();
    convert(&mut mpe, &gestures, Event::note_on(0, 1, 60, 100));
    assert_eq!(
        convert(&mut mpe, &gestures, Event::midi(0, [0xD1, 127, 0])),
        Some(vec![expression(1, 1, 60, ExpressionKind::Pressure, 1.0)])
    );
    assert_eq!(
        convert(&mut mpe, &gestures, Event::control_change(0, 1, 74, 64)),
        None
    );
    convert(&mut mpe, &gestures, Event::note_on(0, 2, 60, 100));
    assert_eq!(
        convert(&mut mpe, &gestures, Event::control_change(0, 2, 74, 127)),
        Some(vec![expression(2, 2, 60, ExpressionKind::Brightness, 1.0)])
    );
}

#[test]
fn configuration_messages_set_the_zones_and_bend_ranges() {
    let (mut mpe, gestures) = (Mpe::new(), [TUNING; CHANNELS]);
    let rpn = |mpe: &mut Mpe, channel: u8, number: u8, value: u8| {
        for (controller, value) in [(101, 0), (100, number), (6, value)] {
            assert_eq!(
                convert(
                    mpe,
                    &gestures,
                    Event::control_change(0, channel, controller, value)
                ),
                None
            );
        }
    };
    // A lower zone of two members and an upper zone of the rest.
    rpn(&mut mpe, 0, 6, 2);
    rpn(&mut mpe, 15, 6, 12);
    assert_eq!(
        convert(&mut mpe, &gestures, Event::note_on(0, 3, 60, 100)),
        Some(vec![on(1, 3, 60)])
    );
    assert_eq!(
        convert(&mut mpe, &gestures, Event::note_on(0, 2, 60, 100)),
        Some(vec![on(2, 2, 60)])
    );
    // A member's bend range is its zone's: 12 semitones from the third channel. A non-registered
    // parameter's data entry after it changes no range.
    rpn(&mut mpe, 3, 0, 12);
    for (controller, value) in [(99, 0), (98, 0), (6, 24)] {
        convert(
            &mut mpe,
            &gestures,
            Event::control_change(0, 14, controller, value),
        );
    }
    assert_eq!(
        convert(&mut mpe, &gestures, bend(14, 8192 + 4096)),
        Some(vec![])
    );
    convert(&mut mpe, &gestures, Event::note_on(0, 14, 62, 100));
    assert_eq!(
        convert(&mut mpe, &gestures, bend(14, 8192 - 4096)),
        Some(vec![expression(3, 14, 62, ExpressionKind::Tuning, -6.0)])
    );
    // The lower zone, of all 15 members, takes the upper one's channels, its manager's too.
    rpn(&mut mpe, 0, 6, 15);
    assert_eq!(
        convert(&mut mpe, &gestures, Event::note_on(0, 15, 64, 100)),
        Some(vec![on(4, 15, 64)])
    );
    // Turning the upper zone off leaves them with the lower one.
    rpn(&mut mpe, 15, 6, 0);
    assert_eq!(
        convert(&mut mpe, &gestures, Event::note_on(0, 15, 65, 100)),
        Some(vec![on(5, 15, 65)])
    );
    // Without members, the zone is off, and the notes of its channels end by key.
    rpn(&mut mpe, 0, 6, 0);
    assert_eq!(
        convert(&mut mpe, &gestures, Event::note_on(0, 1, 64, 100)),
        None
    );
    // A channel back in a zone has no note left from before.
    rpn(&mut mpe, 0, 6, 15);
    assert_eq!(
        convert(&mut mpe, &gestures, bend(15, 8192 + 4096)),
        Some(vec![])
    );
}
