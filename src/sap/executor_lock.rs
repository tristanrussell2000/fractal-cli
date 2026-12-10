//! One executor cycle at a time per SAP user, across Fractal processes on this machine.
//!
//! SAP cannot do it: activation is refused while the class is locked, even for
//! the session holding the lock, so the editing lock cannot span write,
//! activate and run.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use thiserror::Error;

use super::exec_class::executor_class_name;
use crate::journal::JournalError;
use crate::journal::paths::{journal_home, system_key};
use crate::reportable_error::ReportableError;

pub const WAIT_LIMIT: Duration = Duration::from_mins(1);
const POLL_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Debug, Error)]
pub enum ExecutorLockError {
    #[error("another Fractal command is still running {class} after {waited}s", waited = waited.as_secs())]
    Busy { class: String, waited: Duration },
    #[error("could not lock {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Path(#[from] JournalError),
}

impl ReportableError for ExecutorLockError {
    fn code(&self) -> &'static str {
        match self {
            Self::Busy { .. } => "table_write_executor_busy",
            Self::Io { .. } => "table_write_executor_lock_failed",
            Self::Path(error) => error.code(),
        }
    }

    fn hint(&self) -> Option<String> {
        match self {
            Self::Busy { .. } => Some(
                "Nothing was written. Another table write by this SAP user is still running on \
                 this machine; retry once it finishes."
                    .to_owned(),
            ),
            Self::Io { .. } => {
                Some("Check that the directory exists, is writable, and has space.".to_owned())
            }
            Self::Path(error) => error.hint(),
        }
    }
}

/// Held for one executor cycle; the lock is released when it is dropped, or by
/// the OS if the process dies.
#[derive(Debug)]
pub struct ExecutorLock {
    _file: File,
}

/// Waits up to [`WAIT_LIMIT`] for this user's executor on this system.
///
/// Keyed on the host and the user, not the profile: the executor is one
/// repository object per system, shared by every client and profile reaching it.
///
/// # Errors
///
/// Returns [`ExecutorLockError::Busy`] when the wait runs out, and the other
/// variants when the lock file cannot be opened.
pub async fn lock_executor(
    base_url: &str,
    username: &str,
) -> Result<ExecutorLock, ExecutorLockError> {
    let class = executor_class_name(username);
    let path = lock_path(base_url, &class)?;
    acquire(&path, &class, WAIT_LIMIT, POLL_INTERVAL).await
}

fn lock_path(base_url: &str, class: &str) -> Result<PathBuf, JournalError> {
    Ok(journal_home()?.join("locks").join(format!(
        "{}-{}.lock",
        system_key(base_url)?,
        class.to_ascii_lowercase()
    )))
}

async fn acquire(
    path: &Path,
    class: &str,
    limit: Duration,
    poll: Duration,
) -> Result<ExecutorLock, ExecutorLockError> {
    let io = |source| ExecutorLockError::Io {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(io)?;

    let started = Instant::now();
    let mut announced = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(ExecutorLock { _file: file }),
            Err(TryLockError::Error(source)) => return Err(io(source)),
            Err(TryLockError::WouldBlock) => {}
        }
        if started.elapsed() >= limit {
            return Err(ExecutorLockError::Busy {
                class: class.to_owned(),
                waited: limit,
            });
        }
        if !announced {
            eprintln!(
                "waiting for another Fractal table write to finish with {class} (up to {}s)",
                limit.as_secs()
            );
            announced = true;
        }
        tokio::time::sleep(poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(300);
    const POLL: Duration = Duration::from_millis(20);

    #[tokio::test]
    async fn a_second_holder_waits_then_gives_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locks").join("x.lock");
        let _held = acquire(&path, "ZCL_X", SHORT, POLL).await.unwrap();

        let started = Instant::now();
        let error = acquire(&path, "ZCL_X", SHORT, POLL).await.unwrap_err();
        assert_eq!(error.code(), "table_write_executor_busy");
        assert!(started.elapsed() >= SHORT);
    }

    #[tokio::test]
    async fn a_waiter_gets_the_lock_once_it_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.lock");
        let held = acquire(&path, "ZCL_X", SHORT, POLL).await.unwrap();

        let waiter = {
            let path = path.clone();
            tokio::spawn(async move { acquire(&path, "ZCL_X", Duration::from_secs(5), POLL).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(held);
        assert!(waiter.await.unwrap().is_ok());
    }

    #[test]
    fn one_system_and_user_share_a_lock_across_profiles() {
        let class = executor_class_name("developer");
        let first = lock_path("https://sap.example.com:44300", &class).unwrap();
        let second = lock_path("http://SAP.example.com:8000/", &class).unwrap();
        assert_eq!(first, second);
        assert!(
            first
                .to_string_lossy()
                .ends_with("zcl_fractal_exec_developer.lock"),
            "{}",
            first.display()
        );
        assert_ne!(
            first,
            lock_path("https://sap.example.com", &executor_class_name("other")).unwrap()
        );
    }
}
