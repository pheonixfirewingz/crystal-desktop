//! Copies, moves, trashing, restoring and deleting, on one worker thread per
//! batch so a large folder, a full Trash, or a hung network mount never
//! holds up the window.
//!
//! - The worker wakes the UI through a [`Waker`] (on the app's one poll
//!   set): when it starts an item, at most every [`WAKE_INTERVAL`] while
//!   bytes flow, and when it ends.
//! - [`Job::cancel`] is seen between chunks of [`files::COPY_CHUNK`] and
//!   between the entries of a folder being deleted. An unfinished copy is
//!   removed; a move keeps its source until the copy is on the other disk.
//! - Dropping a [`Job`] cancels it without waiting: a worker stuck on a hung
//!   mount finishes on its own. At most [`MAX_DETACHED`] such workers may
//!   linger before new jobs are refused.

use crate::files::{self, Tick};
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Least time between progress wakeups while bytes flow.
const WAKE_INTERVAL: Duration = Duration::from_millis(100);
/// Workers still running after their job was dropped (cancelled).
const MAX_DETACHED: usize = 4;
/// Items in one job at most; Empty Trash takes the first this many.
pub const MAX_ITEMS: usize = 4096;

static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Where a copy or move goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dest {
    /// Into this folder, under the source's name made unique there.
    Into(PathBuf),
    /// At exactly this path, which must not exist.
    At(PathBuf),
}

/// One thing to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Copy(PathBuf, Dest),
    Move(PathBuf, Dest),
    Trash(PathBuf),
    Restore(PathBuf),
    /// Delete a trashed item forever.
    Delete(PathBuf),
    /// Delete everything in these Trash `files` folders forever.
    EmptyTrash(Vec<PathBuf>),
}

impl Op {
    fn verb(&self) -> &'static str {
        match self {
            Self::Copy(..) => "Copying",
            Self::Move(..) => "Moving",
            Self::Trash(_) => "Moving to Trash",
            Self::Restore(_) => "Restoring",
            Self::Delete(_) | Self::EmptyTrash(_) => "Deleting",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Running,
    Done,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub phase: Phase,
    /// "Copying", "Deleting", …
    pub verb: &'static str,
    pub total_items: usize,
    pub done_items: usize,
    /// Bytes to copy (0 when nothing is copied, such as a rename).
    pub total_bytes: u64,
    pub done_bytes: u64,
    /// The item being worked on.
    pub current: String,
    /// The last item made (a copy or a move), to select once done.
    pub created: Option<PathBuf>,
}

impl Snapshot {
    pub fn fraction(&self) -> f32 {
        if self.phase == Phase::Done {
            1.0
        } else if self.total_bytes > 0 {
            (self.done_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        } else if self.total_items > 0 {
            (self.done_items as f64 / self.total_items as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }
}

struct Shared {
    snapshot: Mutex<Snapshot>,
    cancelled: AtomicBool,
}

/// A batch of file operations running on its worker.
pub struct Job {
    shared: Arc<Shared>,
    waker: Arc<Waker>,
}

impl Job {
    /// Starts `ops` in order; the first failure stops the rest.
    pub fn start(ops: Vec<Op>, data_home: PathBuf) -> io::Result<Self> {
        if RUNNING.load(Ordering::Relaxed) >= MAX_DETACHED {
            return Err(io::Error::other(
                "Earlier file operations are still stopping. Try again shortly.",
            ));
        }
        let verb = ops.first().map_or("Working", Op::verb);
        let shared = Arc::new(Shared {
            snapshot: Mutex::new(Snapshot {
                phase: Phase::Running,
                verb,
                total_items: ops.len(),
                done_items: 0,
                total_bytes: 0,
                done_bytes: 0,
                current: String::new(),
                created: None,
            }),
            cancelled: AtomicBool::new(false),
        });
        let waker = Arc::new(Waker::new()?);
        let (worker, wake) = (Arc::clone(&shared), Arc::clone(&waker));
        RUNNING.fetch_add(1, Ordering::Relaxed);
        let spawned = std::thread::Builder::new()
            .name("lattice-files".into())
            .spawn(move || {
                // Reports a panic too, so the UI never waits forever.
                let guard = Finish {
                    shared: &worker,
                    waker: &wake,
                };
                let phase = match run(&ops, &data_home, &worker, &wake) {
                    Ok(()) => Phase::Done,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => Phase::Cancelled,
                    Err(error) => Phase::Failed(error.to_string()),
                };
                guard.finish(phase);
            });
        if let Err(error) = spawned {
            RUNNING.fetch_sub(1, Ordering::Relaxed);
            return Err(error);
        }
        Ok(Self { shared, waker })
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.waker.as_fd()
    }

    /// Takes the worker's wakeups and returns its progress.
    pub fn progress(&mut self) -> Snapshot {
        let _ = self.waker.drain();
        self.snapshot()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared.snapshot.lock().map_or_else(
            |_| Snapshot {
                phase: Phase::Failed("The file operation stopped unexpectedly".into()),
                verb: "Working",
                total_items: 0,
                done_items: 0,
                total_bytes: 0,
                done_bytes: 0,
                current: String::new(),
                created: None,
            },
            |guard| guard.clone(),
        )
    }

    pub fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Sets the final phase and wakes the UI, also when the worker panics.
struct Finish<'a> {
    shared: &'a Shared,
    waker: &'a Waker,
}

impl Finish<'_> {
    fn finish(self, phase: Phase) {
        if let Ok(mut snapshot) = self.shared.snapshot.lock() {
            if phase == Phase::Done {
                snapshot.done_items = snapshot.total_items;
                snapshot.done_bytes = snapshot.total_bytes;
            }
            snapshot.phase = phase;
        }
    }
}

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        if let Ok(mut snapshot) = self.shared.snapshot.lock()
            && snapshot.phase == Phase::Running
        {
            snapshot.phase = Phase::Failed("The file operation stopped unexpectedly".into());
        }
        RUNNING.fetch_sub(1, Ordering::Relaxed);
        self.waker.wake();
    }
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Cancelled")
}

/// Counts bytes and wakes the UI now and then.
struct Progress<'a> {
    shared: &'a Shared,
    waker: &'a Waker,
    last_wake: Instant,
}

impl Progress<'_> {
    fn update(&mut self, change: impl FnOnce(&mut Snapshot)) {
        if let Ok(mut snapshot) = self.shared.snapshot.lock() {
            change(&mut snapshot);
        }
    }

    fn wake(&mut self) {
        self.last_wake = Instant::now();
        self.waker.wake();
    }

    fn tick(&mut self, bytes: u64) -> io::Result<()> {
        if self.shared.cancelled.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if bytes > 0 {
            self.update(|snapshot| snapshot.done_bytes += bytes);
            if self.last_wake.elapsed() >= WAKE_INTERVAL {
                self.wake();
            }
        }
        Ok(())
    }
}

/// Whether moving `source` into `folder` has to copy (another disk).
fn crosses_disks(source: &Path, folder: &Path) -> bool {
    let device = |path: &Path| {
        crystal_sys::fs::metadata(path)
            .ok()
            .map(|meta| crystal_sys::fs::device_id(&meta))
    };
    let from = source.parent().and_then(device);
    from.is_none() || from != device(folder)
}

fn folder_of(dest: &Dest) -> Option<&Path> {
    match dest {
        Dest::Into(folder) => Some(folder),
        Dest::At(path) => path.parent(),
    }
}

fn run(ops: &[Op], data_home: &Path, shared: &Shared, waker: &Waker) -> io::Result<()> {
    let mut progress = Progress {
        shared,
        waker,
        last_wake: Instant::now(),
    };
    // What to delete for Empty Trash, and what will be copied, first.
    let mut expanded = Vec::new();
    for op in ops {
        if let Op::EmptyTrash(trashes) = op {
            for files in trashes {
                let Ok(entries) = crystal_sys::fs::read_dir(files) else {
                    continue;
                };
                for entry in entries.flatten() {
                    if expanded.len() >= MAX_ITEMS {
                        break;
                    }
                    expanded.push(Op::Delete(entry.path()));
                }
            }
        } else {
            expanded.push(op.clone());
        }
        progress.tick(0)?;
    }
    let mut total_bytes = 0u64;
    for op in &expanded {
        let size = match op {
            Op::Copy(source, _) => files::directory_size(source),
            Op::Move(source, dest) if folder_of(dest).is_some_and(|f| crosses_disks(source, f)) => {
                files::directory_size(source)
            }
            _ => 0,
        };
        total_bytes = total_bytes.saturating_add(size);
        progress.tick(0)?;
    }
    progress.update(|snapshot| {
        snapshot.total_items = expanded.len();
        snapshot.total_bytes = total_bytes;
    });
    progress.wake();
    for op in &expanded {
        progress.tick(0)?;
        let source = match op {
            Op::Copy(source, _)
            | Op::Move(source, _)
            | Op::Trash(source)
            | Op::Restore(source)
            | Op::Delete(source) => source,
            Op::EmptyTrash(_) => continue,
        };
        let name = crate::view::basename(source);
        progress.update(|snapshot| snapshot.current = name.clone());
        progress.wake();
        let mut tick = |bytes| progress.tick(bytes);
        let tick: Tick<'_> = &mut tick;
        let created = match op {
            Op::Copy(source, dest) | Op::Move(source, dest) => {
                let target = match dest {
                    Dest::Into(folder) => {
                        let file_name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
                        files::unique_destination(folder, file_name)
                    }
                    Dest::At(path) => path.clone(),
                };
                let result = if matches!(op, Op::Copy(..)) {
                    files::copy_item(source, &target, tick)
                } else {
                    files::move_path(source, &target, tick)
                };
                result.map_err(|error| named(&name, error))?;
                Some(target)
            }
            Op::Trash(source) => {
                files::move_to_trash_at(source, data_home, tick).map_err(|e| named(&name, e))?;
                None
            }
            Op::Restore(source) => {
                files::restore(source, tick).map_err(|e| named(&name, e))?;
                None
            }
            Op::Delete(source) => {
                files::delete_forever(source, tick).map_err(|e| named(&name, e))?;
                None
            }
            Op::EmptyTrash(_) => None,
        };
        progress.update(|snapshot| {
            snapshot.done_items += 1;
            if created.is_some() {
                snapshot.created = created;
            }
        });
    }
    Ok(())
}

/// Puts the item's name in an error, keeping a cancel a cancel.
fn named(name: &str, error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::Interrupted {
        error
    } else {
        io::Error::new(error.kind(), format!("\u{201c}{name}\u{201d}: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_sys::fs;

    fn finish(job: &mut Job) -> Snapshot {
        loop {
            let mut fds = [crystal_sys::poll::PollFd::readable(job.as_fd())];
            crystal_sys::poll::wait(&mut fds, Some(Duration::from_secs(10))).unwrap();
            let snapshot = job.progress();
            if snapshot.phase != Phase::Running {
                return snapshot;
            }
        }
    }

    #[test]
    fn copies_moves_trashes_and_empties_on_the_worker() {
        let root = std::env::temp_dir().join(format!("lattice-ops-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let data = root.join("data");
        fs::create_dir_all(root.join("a/inner")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::write(root.join("a/inner/file"), vec![7u8; 9000]).unwrap();
        let mut job = Job::start(
            vec![
                Op::Copy(root.join("a"), Dest::Into(root.join("b"))),
                Op::Copy(root.join("a"), Dest::Into(root.join("b"))),
            ],
            data.clone(),
        )
        .unwrap();
        let done = finish(&mut job);
        assert_eq!(done.phase, Phase::Done);
        assert_eq!((done.total_bytes, done.done_bytes), (18_000, 18_000));
        assert_eq!(done.created, Some(root.join("b/a (2)")));
        assert_eq!(fs::read(root.join("b/a/inner/file")).unwrap().len(), 9000);

        let mut job = Job::start(
            vec![
                Op::Move(root.join("b/a (2)"), Dest::At(root.join("moved"))),
                Op::Trash(root.join("a")),
            ],
            data.clone(),
        )
        .unwrap();
        assert_eq!(finish(&mut job).phase, Phase::Done);
        assert!(root.join("moved/inner/file").is_file());
        assert!(data.join("Trash/files/a/inner/file").is_file());

        let mut job = Job::start(
            vec![Op::EmptyTrash(vec![data.join("Trash/files")])],
            data.clone(),
        )
        .unwrap();
        let done = finish(&mut job);
        assert_eq!(done.phase, Phase::Done);
        assert_eq!(done.total_items, 1);
        assert_eq!(fs::read_dir(data.join("Trash/files")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(data.join("Trash/info")).unwrap().count(), 0);

        // A failure names the item and stops.
        let mut job = Job::start(
            vec![Op::Copy(root.join("missing"), Dest::Into(root.join("b")))],
            data,
        )
        .unwrap();
        assert!(matches!(finish(&mut job).phase, Phase::Failed(m) if m.contains("missing")));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_cancelled_copy_leaves_nothing_behind() {
        let root = std::env::temp_dir().join(format!("lattice-ops-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("big")).unwrap();
        for index in 0..4 {
            fs::write(root.join(format!("big/{index}")), vec![1u8; 6 << 20]).unwrap();
        }
        fs::create_dir_all(root.join("to")).unwrap();
        let mut job = Job::start(
            vec![Op::Copy(root.join("big"), Dest::Into(root.join("to")))],
            root.join("data"),
        )
        .unwrap();
        job.cancel();
        assert_eq!(finish(&mut job).phase, Phase::Cancelled);
        assert_eq!(fs::read_dir(root.join("to")).unwrap().count(), 0);
        fs::remove_dir_all(&root).unwrap();
    }
}
