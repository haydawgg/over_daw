//! A long steep fader discovered to change after copying a section in MCP.
use daw_core::{AutomationLane, AutomationPoint, Project};

#[test]
fn copying_a_section_preserves_the_steep_automation_tail() {
    let mut p = Project::default();
    let t = p.add_track("Long relay").unwrap();
    let len = 33 * 3840;
    p.track_mut(t).unwrap().volume_automation = AutomationLane {
        enabled: true,
        points: vec![
            AutomationPoint {
                tick: 3839,
                value: 0.0,
                curve: -1.0,
            },
            AutomationPoint {
                tick: len - 1,
                value: 1.0,
                curve: 0.0,
            },
        ],
    };
    let original = p.track(t).unwrap().volume_automation.clone();
    assert!(p.copy_time_to(0, 3840, 3840));
    let edited = &p.track(t).unwrap().volume_automation;
    for tick in (3840..7680).chain((7680..len).step_by(47)).chain([len - 1]) {
        let a = original.value_at(tick).unwrap();
        let b = edited.value_at(tick + 3840).unwrap();
        assert!((a - b).abs() <= 2e-5, "tick {tick}: {a} vs {b}");
    }
    for tick in 0..3840 {
        let a = original.value_at(tick).unwrap();
        let b = edited.value_at(tick).unwrap();
        assert!((a - b).abs() <= 2e-5, "unshifted tick {tick}: {a} vs {b}");
    }
    assert!(edited.points.len() < 4096, "unbounded refinement");
}
