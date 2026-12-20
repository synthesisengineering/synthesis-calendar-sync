//! One local OS lock per directory grant. The empty file is never removed:
//! deleting it would allow another process to lock a different inode.
use super::DirectoryIssue;
use anyhow::{Result, ensure};
use std::{
    fs::{DirBuilder, File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[cfg(not(test))]
fn root() -> Result<PathBuf> {
    use anyhow::Context;
    Ok(crate::profile_dirs()
        .context("Local calendar storage unavailable")?
        .data_local_dir()
        .join("guest-locks"))
}

#[cfg(test)]
fn root() -> Result<PathBuf> {
    thread_local! {
        static TEMP: tempfile::TempDir = tempfile::tempdir().unwrap();
    }
    Ok(TEMP.with(|d| d.path().join("guest-locks")))
}

#[derive(Debug)]
pub(super) struct Guard(File);

impl Drop for Guard {
    fn drop(&mut self) {
        // Release immediately even if another thread is spawning a process
        // and the OS temporarily retains a duplicate of the file descriptor.
        // Closing the final handle also releases the lock after an abrupt exit.
        let _ = self.0.unlock();
    }
}

pub(super) fn acquire(id: &str) -> Result<Guard> {
    // Search runs on a background thread. Bound the wait even when the other
    // operation is a browser sign-in waiting on the user.
    let wait = if cfg!(test) {
        Duration::ZERO
    } else {
        Duration::from_secs(3)
    };
    acquire_at(&root()?, id, wait)
}

fn acquire_at(folder: &Path, id: &str, wait: Duration) -> Result<Guard> {
    ensure!(id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()));
    let mut dir = DirBuilder::new();
    dir.recursive(true);
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        dir.mode(0o700);
        opts.mode(0o600);
    }
    dir.create(folder)?;
    let parent = folder.symlink_metadata()?;
    ensure!(parent.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(parent.permissions().mode() & 0o077 == 0);
    }
    let path = folder.join(id);
    match path.symlink_metadata() {
        Ok(info) => ensure!(info.is_file() && info.len() == 0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let file = opts.open(&path)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {
                let remaining = wait.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    return Err(DirectoryIssue::Busy.into());
                }
                std::thread::sleep(remaining.min(Duration::from_millis(25)));
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    let named = path.symlink_metadata()?;
    let opened = file.metadata()?;
    ensure!(named.is_file() && opened.is_file() && opened.len() == 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(opened.dev() == named.dev() && opened.ino() == named.ino());
        ensure!(opened.nlink() == 1 && opened.mode() & 0o077 == 0 && opened.uid() == parent.uid());
    }
    Ok(Guard(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn busy(result: Result<Guard>) {
        assert_eq!(
            result.unwrap_err().downcast_ref::<DirectoryIssue>(),
            Some(&DirectoryIssue::Busy)
        );
    }

    #[test]
    fn another_window_waits_then_reads_the_published_version() {
        use std::sync::mpsc::channel;
        let dir = root().unwrap();
        let key = "a".repeat(64);
        let first = acquire_at(&dir, &key, Duration::ZERO).unwrap();
        let other = acquire_at(&dir, &"b".repeat(64), Duration::ZERO).unwrap();
        drop(other);
        let (tx, rx) = channel();
        let state = dir.join("invented-version");
        std::fs::write(&state, "old").unwrap();
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                busy(acquire_at(&dir, &key, Duration::from_millis(10)));
                tx.send(()).unwrap();
                let _second = acquire_at(&dir, &key, Duration::from_secs(3)).unwrap();
                std::fs::read_to_string(&state).unwrap()
            });
            rx.recv_timeout(Duration::from_secs(4)).unwrap();
            std::fs::write(&state, "new").unwrap();
            drop(first);
            assert_eq!(reader.join().unwrap(), "new");
        });
        assert_eq!(std::fs::metadata(dir.join(key)).unwrap().len(), 0);
    }

    #[test]
    fn process_exclusion_and_exit_without_destructors() {
        const CHILD: &str = "CALENDAR_TEST_GUEST_LOCK_CHILD";
        let key = "c".repeat(64);
        if let Some(folder) = std::env::var_os(CHILD) {
            // Distinct exit codes prove the child ran this exact test.
            match acquire_at(Path::new(&folder), &key, Duration::ZERO) {
                Ok(_held) => std::process::exit(21),
                Err(e) if e.downcast_ref::<DirectoryIssue>() == Some(&DirectoryIssue::Busy) => {
                    std::process::exit(22)
                }
                Err(e) => panic!("{e}"),
            }
        }
        let dir = root().unwrap();
        let child = || {
            std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "auth::guest_directory::guest_lock::tests::process_exclusion_and_exit_without_destructors"])
            .env(CHILD, &dir)
            .output().unwrap().status.code()
        };
        let held = acquire_at(&dir, &key, Duration::ZERO).unwrap();
        assert_eq!(child(), Some(22));
        drop(held);
        assert_eq!(child(), Some(21));
        let _recovered = acquire_at(&dir, &key, Duration::ZERO).unwrap();
    }

    #[test]
    fn refuses_invalid_names_and_nonempty_files_without_overwriting() {
        let dir = root().unwrap();
        assert!(acquire_at(&dir, "../file", Duration::ZERO).is_err());
        let key = "d".repeat(64);
        drop(acquire_at(&dir, &key, Duration::ZERO).unwrap());
        let path = dir.join(&key);
        std::fs::write(&path, b"sentinel").unwrap();
        assert!(acquire_at(&dir, &key, Duration::ZERO).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"sentinel");
        #[cfg(unix)]
        {
            let other = "e".repeat(64);
            std::os::unix::fs::symlink(&path, dir.join(&other)).unwrap();
            assert!(acquire_at(&dir, &other, Duration::ZERO).is_err());
        }
    }
}
