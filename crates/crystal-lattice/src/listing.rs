//! Reads a folder on a helper thread, so a hung network or FUSE mount
//! never freezes the window: the window waits [`WAIT`] for the listing,
//! which a local folder needs a small part of, then goes on and takes the
//! listing when its [`Waker`] fires.
//!
//! The helper also sets up the folder's inotify watch, whose path lookup
//! blocks on a hung mount too. A listing that is replaced or dropped
//! finishes on its own; at most [`MAX_RUNNING`] may be stuck at once
//! before new ones are refused.

use crate::files::{self, Entry};
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::{PollFd, Waker};
use crystal_sys::watch::DirectoryWatcher;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long the window waits for a listing before going on without it.
#[cfg(not(test))]
pub const WAIT: Duration = Duration::from_millis(150);
/// Tests list on loaded machines; they wait for the result.
#[cfg(test)]
pub const WAIT: Duration = Duration::from_secs(10);
/// Helper threads at most (stuck ones included).
const MAX_RUNNING: usize = 4;

static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// What a helper read.
pub struct Listed {
    pub entries: Vec<Entry>,
    /// The folder's watch, when one was asked for and could be made.
    pub watch: Option<DirectoryWatcher>,
}

type Slot = Arc<Mutex<Option<io::Result<Listed>>>>;

/// A folder being read.
pub struct Listing {
    path: PathBuf,
    waker: Arc<Waker>,
    result: Slot,
}

/// Starts reading `path`, and the Trash `files` folders of other disks
/// when `trashes` names the data home (the Trash view). `watch` also makes
/// the folder's watch.
pub fn start(
    path: PathBuf,
    show_hidden: bool,
    trashes: Option<PathBuf>,
    watch: bool,
) -> io::Result<Listing> {
    if RUNNING.load(Ordering::Relaxed) >= MAX_RUNNING {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "\u{201c}{}\u{201d} is not responding",
                crate::view::basename(&path)
            ),
        ));
    }
    let waker = Arc::new(Waker::new()?);
    let result: Slot = Arc::new(Mutex::new(None));
    let (wake, slot, folder) = (Arc::clone(&waker), Arc::clone(&result), path.clone());
    RUNNING.fetch_add(1, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name("lattice-list".into())
        .spawn(move || {
            let listed = read(&folder, show_hidden, trashes.as_deref(), watch);
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(listed);
            }
            RUNNING.fetch_sub(1, Ordering::Relaxed);
            wake.wake();
        });
    if let Err(error) = spawned {
        RUNNING.fetch_sub(1, Ordering::Relaxed);
        return Err(error);
    }
    Ok(Listing {
        path,
        waker,
        result,
    })
}

fn read(path: &Path, show_hidden: bool, trashes: Option<&Path>, watch: bool) -> io::Result<Listed> {
    let mut entries = files::read_entries(path, show_hidden)?;
    if let Some(data_home) = trashes {
        for other in files::other_trashes(data_home) {
            entries.extend(files::read_entries(&other, true).unwrap_or_default());
        }
        files::sort_entries(&mut entries);
    }
    let watch = watch.then(|| DirectoryWatcher::new(path).ok()).flatten();
    Ok(Listed { entries, watch })
}

impl Listing {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.waker.as_fd()
    }

    /// Waits up to `timeout` for the listing; returns it once read.
    pub fn wait(&mut self, timeout: Duration) -> Option<io::Result<Listed>> {
        if let Some(listed) = self.take() {
            return Some(listed);
        }
        let mut fds = [PollFd::readable(self.waker.as_fd())];
        let _ = crystal_sys::poll::wait(&mut fds, Some(timeout));
        self.take()
    }

    /// The listing, once the helper is done.
    pub fn take(&mut self) -> Option<io::Result<Listed>> {
        let _ = self.waker.drain();
        self.result.lock().ok()?.take()
    }
}
