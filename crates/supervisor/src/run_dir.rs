//! The folder of a run, and the cleanup of folders whose run is gone.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};

use crate::process;

#[derive(Debug, thiserror::Error)]
pub enum RunDirError {
    #[error("cannot use the temporary folder {0}: {1}")]
    Io(PathBuf, io::Error),
    #[error("{0} belongs to another user or is not a folder; set TMPDIR to a folder of your own")]
    NotOurs(PathBuf),
    #[error("could not end the processes {1:?} of the run in {0}")]
    StillRunning(PathBuf, Vec<i32>),
}

/// The temporary folder of one run. Closing or dropping it ends all processes of the run first.
#[derive(Debug)]
pub struct RunDir {
    path: PathBuf,
    id: String,
    /// Held until the end. The kernel releases it even when this process is killed.
    lock: Option<Flock<File>>,
}

impl RunDir {
    /// Create the folder for a new run. Leftovers of runs that no longer exist are removed first;
    /// the second value says how many.
    pub fn create() -> Result<(RunDir, usize), RunDirError> {
        let base = std::env::temp_dir().join(format!("crashwalk-{}", nix::unistd::getuid()));
        RunDir::create_in(&base)
    }

    pub fn create_in(base: &Path) -> Result<(RunDir, usize), RunDirError> {
        let failed = |error| RunDirError::Io(base.to_owned(), error);
        match DirBuilder::new().mode(0o700).create(base) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(failed(error)),
            Ok(()) | Err(_) => {}
        }
        // Not following links: in a shared /tmp, anyone could have put one there.
        let found = fs::symlink_metadata(base).map_err(failed)?;
        if !found.is_dir() || found.uid() != nix::unistd::getuid().as_raw() {
            return Err(RunDirError::NotOurs(base.to_owned()));
        }
        // PostgreSQL reports its folder without links, and processes are compared with it.
        let base = base.canonicalize().map_err(failed)?;

        // One run at a time creates and cleans, so nobody sees a folder without its lock.
        let _guard = lock(&base.join("lock"), FlockArg::LockExclusive).map_err(failed)?;
        let cleaned = clean(&base)?;

        let mut random = [0; 8];
        File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut random)).map_err(failed)?;
        let id = format!("{:016x}", u64::from_ne_bytes(random));
        // The name is short because the path of a Unix socket is limited to 107 bytes.
        let path = base.join(format!("run-{id}"));
        DirBuilder::new().mode(0o700).create(&path).map_err(failed)?;
        let lock = lock(&path.join("lock"), FlockArg::LockExclusiveNonblock).map_err(failed)?;
        Ok((RunDir { path, id, lock: Some(lock) }, cleaned))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The value of [`process::MARKER`] for processes of this run.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// End all processes of the run and remove its folder.
    pub fn close(mut self) -> Result<(), RunDirError> {
        self.end()
    }

    fn end(&mut self) -> Result<(), RunDirError> {
        // Release the lock last: until then no other run touches the folder.
        let Some(lock) = self.lock.take() else {
            return Ok(());
        };
        let ended = remove(&self.path, &self.id);
        drop(lock);
        ended
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        if let Err(error) = self.end() {
            eprintln!("crashwalk: {error}");
        }
    }
}

fn lock(path: &Path, how: FlockArg) -> io::Result<Flock<File>> {
    let file = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(path)?;
    Flock::lock(file, how).map_err(|(_, errno)| io::Error::from(errno))
}

fn remove(path: &Path, id: &str) -> Result<(), RunDirError> {
    let left = process::end_all(id, path);
    if !left.is_empty() {
        return Err(RunDirError::StillRunning(path.to_owned(), left));
    }
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(RunDirError::Io(path.to_owned(), error)),
        Ok(()) | Err(_) => Ok(()),
    }
}

/// Remove the folders of runs that no longer hold their lock.
fn clean(base: &Path) -> Result<usize, RunDirError> {
    let failed = |error| RunDirError::Io(base.to_owned(), error);
    let mut cleaned = 0;
    for entry in fs::read_dir(base).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        let Some(id) = path.file_name().and_then(|name| name.to_str()).and_then(|name| name.strip_prefix("run-"))
        else {
            continue;
        };
        if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        match lock(&path.join("lock"), FlockArg::LockExclusiveNonblock) {
            Ok(_lock) => {
                remove(&path, id)?;
                cleaned += 1;
            }
            // The run is alive.
            Err(error) if error.raw_os_error() == Some(Errno::EWOULDBLOCK as i32) => {}
            Err(error) => return Err(RunDirError::Io(path, error)),
        }
    }
    Ok(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn base(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("crashwalk-test-{name}-{}", std::process::id()))
    }

    #[test]
    fn a_living_run_is_left_alone_and_a_dead_one_is_removed() {
        let base = base("leftover");
        let (living, _) = RunDir::create_in(&base).unwrap();
        // What a killed run leaves behind: a folder, a lock file nobody holds, and a process.
        let dead = base.canonicalize().unwrap().join("run-0123456789abcdef");
        fs::create_dir(&dead).unwrap();
        fs::write(dead.join("lock"), "").unwrap();
        let mut orphan = Command::new("sleep").arg("60").env(process::MARKER, "0123456789abcdef").spawn().unwrap();
        let unrelated = base.join("run-notes");
        fs::create_dir(&unrelated).unwrap();

        let (next, cleaned) = RunDir::create_in(&base).unwrap();
        assert_eq!(cleaned, 1);
        assert!(!dead.exists());
        assert!(!process::is_alive(orphan.id() as i32));
        orphan.wait().unwrap();
        assert!(living.path().exists() && unrelated.exists());
        assert_ne!(living.id(), next.id());

        let path = living.path().to_owned();
        living.close().unwrap();
        assert!(!path.exists());
        drop(next);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_link_in_the_shared_folder_is_not_followed() {
        let (base, target) = (base("link"), base("target"));
        fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, &base).unwrap();
        assert!(matches!(RunDir::create_in(&base), Err(RunDirError::NotOurs(_))));
        fs::remove_file(&base).unwrap();
        fs::remove_dir(&target).unwrap();
    }
}
