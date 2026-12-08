//! Locks that outlive a panicking holder.
//!
//! A client thread that panics is disconnected (see `inner`), but a lock it
//! held is poisoned. Every other thread, the compositor's included, keeps
//! using the data: a request left half applied is far less harm than
//! taking the whole session down.

use std::sync::{Mutex, MutexGuard, PoisonError};

pub(crate) trait Locked<T: ?Sized> {
    /// Locks, ignoring poison.
    fn locked(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> Locked<T> for Mutex<T> {
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poisoned_lock_still_hands_out_its_data() {
        let value = Mutex::new(1);
        let _ = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut guard = value.locked();
                    *guard = 2;
                    panic!("holder panics");
                })
                .join()
        });
        assert!(value.is_poisoned());
        assert_eq!(*value.locked(), 2);
    }
}
