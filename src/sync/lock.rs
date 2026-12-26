//! One sync, handover or pickup of a workspace at a time on this machine,
//! whichever wsx process it runs in. The system frees the lock when its
//! holder dies, so finding `WorkspaceSync::leaving` set while holding it
//! means that a handover was cut short.

use crate::config::Dirs;
use crate::data::sync::is_uuid;
use crate::error::{Error, Result};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

/// How long a command waits for a background sync to get out of the way.
pub const WAIT: Duration = Duration::from_secs(60);

pub struct SyncLock(std::fs::File);

impl Drop for SyncLock {
    fn drop(&mut self) {
        // Closing the file isn't enough: a child that another thread is just
        // starting has a copy of it until it runs its program.
        // SAFETY: the file is still open.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// The lock for `uuid`, or `None` while another holds it.
pub fn try_acquire(dirs: &Dirs, uuid: &str) -> Result<Option<SyncLock>> {
    if !is_uuid(uuid) {
        return Err(Error::UserInput(format!("{uuid:?} is not a sync id")));
    }
    let dir = dirs.sync_dir().join("locks");
    super::bundle::create_dirs(&dir)?;
    // Never deleted: another process could then lock a new file by this name
    // while the old one is still held.
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(uuid))?;
    // SAFETY: `file` is open for as long as the call takes.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(SyncLock(file)));
    }
    let e = std::io::Error::last_os_error();
    match e.kind() {
        std::io::ErrorKind::WouldBlock => Ok(None),
        _ => Err(e.into()),
    }
}

/// `try_acquire`, waiting up to `wait` for its turn.
pub async fn acquire(dirs: &Dirs, uuid: &str, wait: Duration) -> Result<SyncLock> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(lock) = try_acquire(dirs, uuid)? {
            return Ok(lock);
        }
        if Instant::now() >= deadline {
            return Err(Error::UserInput(
                "another wsx is still syncing this workspace; try again in a moment".into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_holder_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::for_test(tmp.path());
        let id = crate::data::sync::new_uuid();
        let held = try_acquire(&dirs, &id).unwrap();
        assert!(held.is_some());
        assert!(try_acquire(&dirs, &id).unwrap().is_none());
        assert!(acquire(&dirs, &id, Duration::ZERO).await.is_err());
        let other = crate::data::sync::new_uuid();
        assert!(try_acquire(&dirs, &other).unwrap().is_some());
        // As a child process being started has.
        let copy = held.as_ref().unwrap().0.try_clone().unwrap();
        drop(held);
        assert!(try_acquire(&dirs, &id).unwrap().is_some());
        drop(copy);
        assert!(try_acquire(&dirs, "../x").is_err());
    }
}
