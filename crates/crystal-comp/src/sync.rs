//! Locks that outlive a panicking holder.
//!
//! A client thread that panics is disconnected (see `inner`), but a lock it
//! held is poisoned. Every other thread, the compositor's included, keeps
//! using the data: a request left half applied is far less harm than
//! taking the whole session down.

use std::ops::{Deref, DerefMut};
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

/// A value that counts its mutable borrows: [`Tracked::generation`]
/// changes whenever the value may have changed, so a reader can skip work
/// when it has not.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tracked<T> {
    value: T,
    generation: u64,
}

impl<T> Tracked<T> {
    pub(crate) fn new(value: T) -> Self {
        Self {
            value,
            generation: 0,
        }
    }

    /// Changes after every mutable borrow (wrapping, so only equality
    /// means anything).
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

impl<T> From<T> for Tracked<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> Deref for Tracked<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Tracked<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.generation = self.generation.wrapping_add(1);
        &mut self.value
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

    #[test]
    fn only_a_mutable_borrow_changes_the_generation() {
        let mut list = Tracked::new(vec![1]);
        let start = list.generation();
        assert_eq!(list.len(), 1);
        assert_eq!(list.generation(), start);
        list.push(2);
        assert_ne!(list.generation(), start);
    }
}
