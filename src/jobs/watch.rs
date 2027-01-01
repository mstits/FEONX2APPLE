//! Read-only status for a build owned by another launcher. The build lock
//! determines whether a worker is active. A log can describe a step, but
//! never authorizes a launch or establishes success.
use super::{BuildLog, Phase, check_dir};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub struct Watch {
    lock: File,
    log: File,
    monitor: BuildLog,
    started: Instant,
    elapsed: Duration,
}

fn busy(lock: &File) -> bool {
    match lock.try_lock_shared() {
        Err(TryLockError::WouldBlock) => true,
        Ok(()) => {
            let _ = lock.unlock();
            false
        }
        Err(_) => false,
    }
}

fn regular(path: &Path) -> Option<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    f.metadata().ok()?.is_file().then_some(f)
}

impl Watch {
    pub fn active() -> Option<Self> {
        Self::at(&super::root().ok()?)
    }

    pub(super) fn at(root: &Path) -> Option<Self> {
        check_dir(root).ok()?;
        let lock = regular(&root.join("build.lock"))?;
        if !busy(&lock) {
            return None;
        }
        let games = root.join("Games");
        check_dir(&games).ok()?;
        let (stamp, folder) = fs::read_dir(games)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let ms = entry.file_name().to_str()?.parse::<u64>().ok()?;
                Some((ms, entry.path()))
            })
            .max_by_key(|e| e.0)?;
        check_dir(&folder).ok()?;
        let log = regular(&folder.join("build.log"))?;
        let now = SystemTime::now();
        let age = now
            .duration_since(log.metadata().ok()?.modified().ok()?)
            .unwrap_or_default();
        // Setup also takes build.lock. Ignore old logs unless this run
        // still holds its own marker during a quiet step such as signing.
        // Older launchers have no marker and can only show recent logs.
        if age > Duration::from_secs(90) && !busy(&log) {
            return None;
        }
        let elapsed = now
            .duration_since(UNIX_EPOCH.checked_add(Duration::from_millis(stamp))?)
            .ok()?;
        Some(Self {
            lock,
            log,
            monitor: BuildLog::default(),
            started: Instant::now(),
            elapsed,
        })
    }

    pub fn status(&mut self) -> Option<String> {
        if !busy(&self.lock) {
            return None;
        }
        let now = Instant::now();
        let elapsed = self
            .elapsed
            .saturating_add(now.duration_since(self.started));
        let phase = Phase::Building(self.monitor.sample(&self.log, now));
        Some(phase.message(elapsed.as_secs()))
    }
}
