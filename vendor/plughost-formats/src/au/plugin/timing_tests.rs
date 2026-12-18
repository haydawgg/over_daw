use super::*;

#[test]
fn an_announced_timing_is_read_without_waiting_for_a_busy_au_engine() {
    // SAFETY: the tests load only the repository's fixtures and Apple's own units.
    let mut plugin = unsafe { Plugin::new("6175667864656C796170706C") }.unwrap();
    plugin.prepare(&crate::timing_tests::config()).unwrap();
    assert_eq!(plugin.poll_timing(), None);
    let read = crate::timing_tests::while_busy(Arc::clone(&plugin.engine), || {
        plugin.properties.as_ref().unwrap().announce_timing();
        plugin.poll_timing()
    });
    assert_eq!(read.unwrap().latency, plugin.timing().unwrap().latency);
    assert_eq!(plugin.poll_timing(), None);
}
