use std::ffi::c_void;

use objc2_core_foundation::{CFAbsoluteTimeGetCurrent, CFRunLoopTimer, CFRunLoopTimerContext};

use super::*;

#[test]
fn completion_can_arrive_from_another_thread_or_the_waiting_run_loop() {
    std::thread::spawn(|| {
        let completed = Slot::<u32>::new();
        completed.fill(11);
        assert_eq!(completed.wait(), 11);
        let other = completed.clone();
        let thread = std::thread::spawn(move || other.fill(23));
        assert_eq!(completed.wait(), 23);
        thread.join().unwrap();

        /// # Safety
        ///
        /// `context` is the timer's slot, which outlives the timer.
        unsafe extern "C-unwind" fn tick(_: *mut CFRunLoopTimer, context: *mut c_void) {
            // SAFETY: the timer is invalidated before this slot goes out of scope.
            unsafe { &*context.cast::<Slot<u32>>() }.fill(37);
        }
        let mut context = CFRunLoopTimerContext {
            version: 0,
            info: std::ptr::from_ref(&completed).cast_mut().cast(),
            retain: None,
            release: None,
            copyDescription: None,
        };
        // SAFETY: `tick` matches the callback signature, and the context it reads outlives the
        // timer.
        let timer = unsafe {
            CFRunLoopTimer::new(
                None,
                CFAbsoluteTimeGetCurrent() + 0.001,
                0.0,
                0,
                0,
                Some(tick),
                &mut context,
            )
        }
        .unwrap();
        CFRunLoop::current()
            .unwrap()
            // SAFETY: `kCFRunLoopDefaultMode` is an immutable CoreFoundation constant.
            .add_timer(Some(&timer), unsafe { kCFRunLoopDefaultMode });
        assert_eq!(completed.wait(), 37);
        timer.invalidate();
    })
    .join()
    .unwrap();
}
