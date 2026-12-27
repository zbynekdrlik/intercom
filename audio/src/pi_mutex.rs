//! A mutex that lends its holder the priority of the most urgent thread waiting for it
//! (intercom#137).
//!
//! `std::sync::Mutex` does not. On cam5 (27.12.2026) the SCHED_OTHER `monitor` thread lost its CPU
//! to the video encoder inside a lock the SCHED_FIFO `audio` thread needed, and `audio` waited
//! 11.5 ms for work of less than 0.1 ms: a gap in the headset. With `PTHREAD_PRIO_INHERIT` the
//! kernel runs the holder at the waiter's priority until it lets go. It needs no grant.
//!
//! The holder's own work still counts, so the rule stays: no I/O and no logging inside the lock.
//! There is no poisoning: a panic lets go of the lock and the next holder sees what it left. The camera
//! box service ends on any panic; the hub does not, so mind this before the hub takes one.

use std::cell::UnsafeCell;
use std::io;
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ops::{Deref, DerefMut};

pub struct PiMutex<T> {
    /// Boxed: a pthread mutex must not move while it is in use.
    raw: Box<UnsafeCell<libc::pthread_mutex_t>>,
    value: UnsafeCell<T>,
}

// SAFETY: the lock lets one thread at a time at the value, which may then be used and dropped on
// that thread (`T: Send`); the pthread mutex itself may be used from any thread.
unsafe impl<T: Send> Send for PiMutex<T> {}
unsafe impl<T: Send> Sync for PiMutex<T> {}

/// Panics when `rc`, the result of a pthread call, is an error.
fn check(rc: libc::c_int, what: &str) {
    assert!(rc == 0, "{what}: {}", io::Error::from_raw_os_error(rc));
}

impl<T> PiMutex<T> {
    /// Panics on a kernel without priority inheritance (`CONFIG_FUTEX_PI`).
    pub fn new(value: T) -> Self {
        // SAFETY: a pthread mutex is plain data that `pthread_mutex_init` fills in below, before
        // anything else uses it.
        let raw = Box::new(UnsafeCell::new(unsafe {
            MaybeUninit::<libc::pthread_mutex_t>::zeroed().assume_init()
        }));
        let mut attr = MaybeUninit::<libc::pthread_mutexattr_t>::uninit();
        // SAFETY: `attr` is initialised by the first call and destroyed by the last, and `raw` is at
        // its final address. A second lock by the holder is an error (`ERRORCHECK`), never a hang.
        unsafe {
            check(libc::pthread_mutexattr_init(attr.as_mut_ptr()), "mutexattr");
            let kind = libc::PTHREAD_MUTEX_ERRORCHECK;
            check(
                libc::pthread_mutexattr_settype(attr.as_mut_ptr(), kind),
                "mutex type",
            );
            let protocol = libc::PTHREAD_PRIO_INHERIT;
            check(
                libc::pthread_mutexattr_setprotocol(attr.as_mut_ptr(), protocol),
                "mutex priority inheritance",
            );
            check(
                libc::pthread_mutex_init(raw.get(), attr.as_ptr()),
                "a mutex with priority inheritance",
            );
            libc::pthread_mutexattr_destroy(attr.as_mut_ptr());
        }
        PiMutex {
            raw,
            value: UnsafeCell::new(value),
        }
    }

    /// Wait for the lock. Panics when this thread holds it already.
    pub fn lock(&self) -> PiMutexGuard<'_, T> {
        // SAFETY: the mutex was initialised in `new` and lives as long as `self`.
        check(unsafe { libc::pthread_mutex_lock(self.raw.get()) }, "lock");
        PiMutexGuard {
            mutex: self,
            _same_thread: PhantomData,
        }
    }
}

impl<T> Drop for PiMutex<T> {
    fn drop(&mut self) {
        // SAFETY: `&mut self`: no guard is left, so nobody holds it or waits for it.
        unsafe { libc::pthread_mutex_destroy(self.raw.get()) };
    }
}

/// The lock, held. It stays on its thread: only the thread that took it may let it go.
#[must_use = "the lock is let go at once"]
pub struct PiMutexGuard<'a, T> {
    mutex: &'a PiMutex<T>,
    _same_thread: PhantomData<*const ()>,
}

// SAFETY: a shared guard only gives `&T`.
unsafe impl<T: Sync> Sync for PiMutexGuard<'_, T> {}

impl<T> Deref for PiMutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this thread holds the lock.
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T> DerefMut for PiMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this thread holds the lock, and `&mut self` makes it the only reference.
        unsafe { &mut *self.mutex.value.get() }
    }
}

impl<T> Drop for PiMutexGuard<'_, T> {
    fn drop(&mut self) {
        // SAFETY: this thread took the lock and still holds it.
        unsafe { libc::pthread_mutex_unlock(self.mutex.raw.get()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn one_thread_at_a_time() {
        let sum = Arc::new(PiMutex::new(0u64));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let sum = Arc::clone(&sum);
                std::thread::spawn(move || {
                    for _ in 0..20_000 {
                        let mut sum = sum.lock();
                        let before = *sum;
                        std::hint::black_box(&before);
                        *sum = before + 1;
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(*sum.lock(), 80_000);
    }

    #[test]
    fn a_panic_inside_lets_go_of_the_lock() {
        let value = Arc::new(PiMutex::new(1));
        let inside = Arc::clone(&value);
        let panicked = std::thread::spawn(move || {
            let mut value = inside.lock();
            *value = 2;
            panic!("inside the lock");
        })
        .join();
        assert!(panicked.is_err());
        assert_eq!(*value.lock(), 2);
    }

    #[test]
    #[should_panic(expected = "lock: ")]
    fn a_second_lock_by_the_holder_panics_instead_of_hanging() {
        let value = PiMutex::new(());
        let _held = value.lock();
        let _again = value.lock();
    }

    #[test]
    fn the_value_is_dropped_with_the_mutex() {
        let value = Arc::new(());
        let mutex = PiMutex::new(Arc::clone(&value));
        assert_eq!(Arc::strong_count(&value), 2);
        drop(mutex);
        assert_eq!(Arc::strong_count(&value), 1);
    }
}
