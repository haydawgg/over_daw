//! Storage that host callbacks and the host share on the processing thread without an OS lock.
//!
//! A plugin calls the host's event and parameter callbacks during `process`, and the host fills
//! and drains the same storage on the processing thread between its calls. One atomic state says
//! who holds the storage. A callback that finds another callback holding it, as when a plugin
//! reads its events from several threads, spins until that callback returns, which runs no
//! plugin code and does not block. A callback that finds the host holding it fails at once, as
//! when a plugin calls from another thread while the host prepares or collects a block, or while
//! the host itself is in the plugin. The host spins while a callback holds the storage.

use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU8, Ordering};

const FREE: u8 = 0;
const HOST: u8 = 1;
const CALLBACK: u8 = 2;

/// A value that one claim at a time reaches.
pub(crate) struct Exclusive<T> {
    state: AtomicU8,
    value: UnsafeCell<T>,
}

// SAFETY: the value is reached only through a `Claim`, and `state` lets one `Claim` exist at a
// time, with acquire and release ordering between consecutive claims, so threads that share an
// `Exclusive` hand the value from one to the next as with a `Mutex`, which needs only `T: Send`.
unsafe impl<T: Send> Sync for Exclusive<T> {}

impl<T> Exclusive<T> {
    pub fn new(value: T) -> Exclusive<T> {
        Exclusive {
            state: AtomicU8::new(FREE),
            value: UnsafeCell::new(value),
        }
    }

    fn take(&self, holder: u8) -> Result<Claim<'_, T>, u8> {
        self.state
            .compare_exchange(FREE, holder, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Claim {
                cell: self,
                _value: PhantomData,
            })
    }

    fn wait_while(&self, holder: u8) {
        while self.state.load(Ordering::Relaxed) == holder {
            std::hint::spin_loop();
        }
    }

    /// The value for a plugin's callback, waiting while another callback holds it; `None` while
    /// the host holds it.
    pub fn claim_as_callback(&self) -> Option<Claim<'_, T>> {
        loop {
            match self.take(CALLBACK) {
                Ok(claim) => return Some(claim),
                Err(HOST) => return None,
                Err(_) => self.wait_while(CALLBACK),
            }
        }
    }

    /// The value for the host, waiting while a callback holds it. The calling thread must not
    /// hold a claim on this value already, or it never returns.
    pub fn claim_as_host(&self) -> Claim<'_, T> {
        loop {
            match self.take(HOST) {
                Ok(claim) => return claim,
                Err(holder) => self.wait_while(holder),
            }
        }
    }
}

/// Access to an `Exclusive` value until dropped.
pub(crate) struct Claim<'a, T> {
    cell: &'a Exclusive<T>,
    /// Sends and shares like `&mut T`, which is what it hands out.
    _value: PhantomData<&'a mut T>,
}

impl<T> Deref for Claim<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: this claim moved `state` from `FREE`, so no other `Claim`, and no reference
        // into the value, exists until it is dropped.
        unsafe { &*self.cell.value.get() }
    }
}

impl<T> DerefMut for Claim<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as in `deref`; `&mut self` keeps the shared references it handed out from
        // overlapping this one.
        unsafe { &mut *self.cell.value.get() }
    }
}

impl<T> Drop for Claim<'_, T> {
    fn drop(&mut self) {
        self.cell.state.store(FREE, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_callback_fails_while_the_host_holds_the_value() {
        let cell = Exclusive::new(1);
        let mut host = cell.claim_as_host();
        *host += 1;
        assert!(cell.claim_as_callback().is_none());
        drop(host);
        assert_eq!(*cell.claim_as_callback().expect("released"), 2);
    }

    #[test]
    fn a_callback_waits_for_another_callback_and_succeeds() {
        let cell = Exclusive::new(0);
        std::thread::scope(|scope| {
            let mut first = cell.claim_as_callback().expect("free");
            let second = scope.spawn(|| cell.claim_as_callback().map(|mut value| *value += 1));
            *first += 1;
            drop(first);
            assert_eq!(second.join().expect("thread"), Some(()));
        });
        assert_eq!(*cell.claim_as_host(), 2);
    }

    #[test]
    fn claims_from_several_threads_see_every_update() {
        let cell = Arc::new(Exclusive::new(0u64));
        let threads: Vec<_> = (0..4)
            .map(|thread| {
                let cell = Arc::clone(&cell);
                std::thread::spawn(move || {
                    for _ in 0..10_000 {
                        if thread % 2 == 0 {
                            *cell.claim_as_host() += 1;
                        } else {
                            // Retried when it meets the host, so that every increment lands.
                            while cell
                                .claim_as_callback()
                                .map(|mut value| *value += 1)
                                .is_none()
                            {}
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("thread");
        }
        assert_eq!(*cell.claim_as_host(), 40_000);
    }
}
