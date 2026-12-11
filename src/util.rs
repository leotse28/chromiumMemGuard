// src/util.rs
// Small shared helpers.

use std::sync::{Mutex, MutexGuard, TryLockError};

/// Lock a mutex, recovering from poisoning instead of panicking.
///
/// One panicking worker must not make every later IPC command fail (P-23).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Try to lock without waiting; poisoned locks are recovered like [`lock`].
///
/// Returns `None` only when another thread currently holds the lock. Without
/// the poison branch a single panic while holding `cycle_lock` would make the
/// daemon skip every future round.
pub fn try_lock<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_a_poisoned_try_lock() {
        let m = Mutex::new(7u32);
        let _ = std::panic::catch_unwind(|| {
            let _g = m.lock().unwrap();
            panic!("poison");
        });
        assert_eq!(*try_lock(&m).expect("poisoned lock must recover"), 7);
    }
}
