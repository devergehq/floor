//! What an update of the Millryte app asks of a command: the shared lock, the journal, and safe mode.
//! See parts 4 and 5 of its agreement (docs/tool-agreement.md in the millryte repository).
use crate::{Exit, Res};
use serde_json::{json, Value};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A copy on trial: it contacts nothing, and refuses the real store.
pub fn safe_mode() -> bool {
    std::env::var_os("MILLRYTE_SAFE_MODE").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Only a copy may be pointed at another folder.
pub fn home() -> Option<PathBuf> {
    let moved = std::env::var_os("MILLRYTE_HOME").filter(|v| safe_mode() && !v.is_empty());
    moved.map(PathBuf::from).or_else(|| Some(std::env::home_dir()?.join(".millryte")))
}

/// The lock a command was started with. Without one there is no app, and nothing here applies.
pub struct Lock {
    file: File,
    home: PathBuf,
    /// How often the app had been swapped when this version was chosen to run.
    swaps: Option<i64>,
}

/// What to do after a pause.
pub enum Next {
    Look,
    /// Another version is in place now, so this one must not look again.
    Updated,
}

/// The shared lock, if this command was handed one. Call it before any file is opened, or one could land
/// on a stale number and pass for the lock.
pub fn inherited() -> Option<Lock> {
    let fd: i32 = std::env::var("MILLRYTE_LOCK_FD").ok()?.parse().ok().filter(|fd| *fd > 2)?;
    let home = home()?;
    let real = std::fs::metadata(home.join("lock")).ok()?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 || (st.st_dev as u64, st.st_ino as u64) != (real.dev(), real.ino()) {
        return None;
    }
    close_on_exec(fd);
    let swaps = std::env::var("MILLRYTE_SWAPS").ok().and_then(|v| v.parse().ok());
    Some(Lock { file: unsafe { File::from_raw_fd(fd) }, home, swaps })
}

/// Otherwise a program started from here keeps the file, and with it the lock or the port.
pub fn close_on_exec(fd: i32) {
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
}

impl Lock {
    /// Lets go for this long, then takes the lock again once no update is in the way. The store must be
    /// closed. Past the deadline it gives up, but only if an update is what it is waiting for.
    pub fn pause(&self, how_long: Duration, deadline: Option<Instant>) -> Res<Next> {
        let fd = self.file.as_raw_fd();
        unsafe { libc::flock(fd, libc::LOCK_UN) };
        std::thread::sleep(how_long);
        loop {
            let mut again = Duration::from_millis(100);
            if unsafe { libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) } == 0 {
                // Read after taking the lock. Before it, the answer could be out of date by now.
                match self.journal() {
                    Some(swaps) if self.swaps.is_some_and(|began| began != swaps) => return Ok(Next::Updated),
                    Some(_) => return Ok(Next::Look),
                    None => {
                        unsafe { libc::flock(fd, libc::LOCK_UN) };
                        again = Duration::from_secs(1);
                    }
                }
            }
            if let Some(d) = deadline {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(Exit(75, "an update is running, try again in a minute".into()).into());
                }
                again = again.min(left);
            }
            std::thread::sleep(again);
        }
    }

    /// How often the app has been swapped, or nothing while commands must wait.
    fn journal(&self) -> Option<i64> {
        match std::fs::read(self.home.join("journal.json")) {
            Ok(text) => go(&serde_json::from_slice(&text).ok()?),
            // No file means no update, now or ever.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(0),
            Err(_) => None,
        }
    }
}

/// Reads the journal's table. Anything not understood means wait.
fn go(j: &Value) -> Option<i64> {
    let run = j["format"] == 1
        && match j["state"].as_str()? {
            "none" | "trying" | "done" => true,
            "holding" | "backing_up" | "ready" | "swapped" | "going_back" => j["stores"] == json!([]),
            _ => false,
        };
    run.then(|| j["swaps"].as_i64().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_journal_says_when_commands_run_and_when_they_wait() {
        let j = |state: &str, stores: Value| go(&json!({ "format": 1, "state": state, "swaps": 7, "stores": stores }));
        let some = || json!([{ "tool": "review-desk", "from": 1, "to": 2 }]);
        for s in ["none", "trying", "done"] {
            assert_eq!((j(s, json!([])), j(s, some())), (Some(7), Some(7)), "{s}");
        }
        for s in ["holding", "backing_up", "ready", "swapped", "going_back"] {
            assert_eq!((j(s, json!([])), j(s, some()), j(s, Value::Null)), (Some(7), None, None), "{s}");
        }
        assert_eq!(j("resting", json!([])), None);
        assert_eq!(go(&json!({ "format": 2, "state": "none", "swaps": 7, "stores": [] })), None);
        assert_eq!(go(&json!("none")), None);
    }
}
