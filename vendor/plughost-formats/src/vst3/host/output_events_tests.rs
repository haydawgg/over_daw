use super::*;
use vst3::Steinberg::Vst::{Event__type0, NoteExpressionValueEvent, NoteOffEvent, NoteOnEvent};

fn native(kind: u32, body: Event__type0) -> Event {
    Event {
        busIndex: 0,
        sampleOffset: 0,
        ppqPosition: 0.0,
        flags: 0,
        r#type: kind as u16,
        __field0: body,
    }
}

fn note_on(pitch: i16, id: i32, tuning: f32) -> Event {
    native(
        NOTE_ON,
        Event__type0 {
            noteOn: NoteOnEvent {
                channel: 0,
                pitch,
                tuning,
                velocity: 0.5,
                length: 0,
                noteId: id,
            },
        },
    )
}

fn note_off(pitch: i16, id: i32) -> Event {
    native(
        NOTE_OFF,
        Event__type0 {
            noteOff: NoteOffEvent {
                channel: 0,
                pitch,
                velocity: 0.0,
                noteId: id,
                tuning: 0.0,
            },
        },
    )
}

/// Five octaves up for the note with `id`.
fn tuning(id: i32) -> Event {
    native(
        NOTE_EXPRESSION_VALUE,
        Event__type0 {
            noteExpressionValue: NoteExpressionValueEvent {
                typeId: note_expression::type_id(ExpressionKind::Tuning).unwrap(),
                noteId: id,
                value: 0.75,
            },
        },
    )
}

/// What the plugin's `events` become in one block, and how many had no portable form.
fn block(list: &OutputEventList, events: &[Event]) -> (Events, u64) {
    for event in events {
        let mut event = *event;
        // SAFETY: `event` is a local.
        assert_eq!(unsafe { list.addEvent(&mut event) }, kResultOk);
    }
    let mut taken = Events::for_block();
    list.take(&mut taken, 1);
    (taken, list.take_unconvertible())
}

fn data(events: &Events) -> Vec<EventData<'_>> {
    events.iter().map(|event| event.data).collect()
}

fn five_octaves_up(key: u8, id: Option<u32>) -> EventData<'static> {
    let mut expression = NoteExpression::new(0, key, ExpressionKind::Tuning, 60.0);
    expression.id = id;
    EventData::Expression(expression)
}

#[test]
fn notes_ended_by_key_leave_room_to_follow_later_notes() {
    let list = OutputEventList::new().unwrap();
    for id in 0..MAX_BLOCK_EVENTS as i32 {
        let (_, unconvertible) = block(&list, &[note_on(60, id, 0.0), note_off(60, -1)]);
        assert_eq!(unconvertible, 0);
    }
    let (taken, unconvertible) = block(&list, &[note_on(62, 9999, 0.0), tuning(9999)]);
    assert_eq!(unconvertible, 0);
    assert_eq!(data(&taken)[1], five_octaves_up(62, Some(9999)));
}

#[test]
fn past_the_budget_new_notes_are_refused_and_releases_keep_their_room() {
    let list = OutputEventList::new().unwrap();
    let add = |event: Event| {
        let mut event = event;
        // SAFETY: `event` is a local.
        unsafe { list.addEvent(&mut event) }
    };
    assert_eq!(add(note_on(60, 5, 0.0)), kResultOk);
    // Each note on keeps a place for its note off.
    for key in 0..(MAX_BLOCK_EVENTS as i16 - 2) / 2 {
        assert_eq!(add(note_on(key % 128, -1, 0.0)), kResultOk);
    }
    assert_eq!(add(note_on(62, -1, 0.0)), kResultFalse);
    // A refused note's expression has no note to name.
    assert_eq!(add(tuning(9999)), kResultOk);
    assert_eq!(add(note_off(60, 5)), kResultOk);
    assert!(list.output.claim_as_host().sounding.is_empty());
    let mut taken = Events::for_block();
    list.take(&mut taken, 1);
    assert_eq!(taken.len(), MAX_BLOCK_EVENTS / 2 + 1);
    assert_eq!(
        taken.iter().next_back().unwrap().data,
        EventData::NoteOff(Note::new(0, 60, 0.0).with_id(5))
    );
    assert_eq!(list.take_refused(), 1);
    assert_eq!(list.take_unconvertible(), 1);
}

#[test]
fn an_event_added_while_the_host_takes_the_block_is_refused_without_waiting() {
    let list = OutputEventList::new().unwrap();
    {
        let _host = list.output.claim_as_host();
        let mut event = note_on(60, -1, 0.0);
        // SAFETY: `event` is a local.
        assert_eq!(unsafe { list.addEvent(&mut event) }, kResultFalse);
        // SAFETY: `list` is a live list.
        assert_eq!(unsafe { list.getEventCount() }, 0);
    }
    let (taken, unconvertible) = block(&list, &[note_on(60, -1, 0.0)]);
    assert_eq!((taken.len(), unconvertible), (1, 0));
}

#[test]
fn notes_with_ids_from_the_plugins_own_range_take_their_expressions_by_key() {
    let list = OutputEventList::new().unwrap();
    let (taken, unconvertible) = block(&list, &[note_on(60, -5000, 0.0), tuning(-5000)]);
    assert_eq!(unconvertible, 0);
    assert_eq!(
        data(&taken),
        [
            EventData::NoteOn(Note::new(0, 60, 0.5)),
            five_octaves_up(60, None)
        ]
    );
}

#[test]
fn a_note_on_with_a_tuning_that_is_not_a_number_plays_untuned() {
    let list = OutputEventList::new().unwrap();
    let (taken, unconvertible) = block(&list, &[note_on(60, 3, f32::NAN)]);
    assert_eq!(unconvertible, 0);
    assert_eq!(
        data(&taken),
        [EventData::NoteOn(Note::new(0, 60, 0.5).with_id(3))]
    );
}
