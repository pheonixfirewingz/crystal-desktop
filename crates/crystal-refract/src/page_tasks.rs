//! The background work every settings page runs off the UI thread.

use crystal_sys::fd::BorrowedFd;

use crate::admin::Task;

/// A page's loader, which reads its snapshot, and its one job, which
/// changes something. Each wakes the UI's poll set when it finishes.
pub struct PageTasks<Snapshot, Job> {
    loader: Option<Task<Snapshot>>,
    job: Option<Task<Job>>,
}

impl<Snapshot: Send + 'static, Job: Send + 'static> PageTasks<Snapshot, Job> {
    pub const fn new() -> Self {
        Self {
            loader: None,
            job: None,
        }
    }

    /// Starts a read, replacing one in flight.
    pub fn load(&mut self, name: &str, work: impl FnOnce() -> Snapshot + Send + 'static) {
        self.loader = Task::spawn(name, work).ok();
    }

    pub fn loading(&self) -> bool {
        self.loader.is_some()
    }

    /// Whether a job runs.
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Starts `work` unless a job already runs.
    pub fn start(&mut self, name: &str, work: impl FnOnce() -> Job + Send + 'static) {
        if self.job.is_none() {
            self.job = Task::spawn(name, work).ok();
        }
    }

    /// The loader's and the running job's wakers.
    pub fn fds(&self) -> [Option<BorrowedFd<'_>>; 2] {
        [
            self.loader.as_ref().map(Task::as_fd),
            self.job.as_ref().map(Task::as_fd),
        ]
    }

    /// The snapshot, once the loader finished.
    pub fn loaded(&mut self) -> Option<Snapshot> {
        let snapshot = self.loader.as_ref().and_then(Task::take)?;
        self.loader = None;
        Some(snapshot)
    }

    /// The job's result, once it finished.
    pub fn finished(&mut self) -> Option<Job> {
        let result = self.job.as_ref().and_then(Task::take)?;
        self.job = None;
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(fd: BorrowedFd<'_>) {
        let mut ready = [crystal_sys::poll::PollFd::readable(fd)];
        crystal_sys::poll::wait(&mut ready, Some(std::time::Duration::from_secs(5))).unwrap();
    }

    #[test]
    fn delivers_each_result_once_and_frees_its_slot() {
        let mut tasks = PageTasks::<u8, &str>::new();
        tasks.load("test-load", || 1);
        tasks.start("test-job", || "done");
        tasks.start("test-job", || "second");
        assert!(tasks.loading() && tasks.busy());

        let [loader, _] = tasks.fds();
        wait(loader.unwrap());
        assert_eq!(tasks.loaded(), Some(1));
        assert!(!tasks.loading() && tasks.fds()[0].is_none());

        let [_, job] = tasks.fds();
        wait(job.unwrap());
        assert_eq!(tasks.finished(), Some("done"));
        assert!(!tasks.busy() && tasks.finished().is_none());
    }
}
