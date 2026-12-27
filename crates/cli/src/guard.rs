//! Makes sure that no service is left running, also if unblame is killed.
//!
//! Every service runs in a process group of its own, so that a stop also
//! reaches the programs the service starts. A second, small unblame process,
//! the guard, keeps a list of these groups. unblame tells it about every
//! service it starts and stops, through a pipe to the guard's standard input.
//!
//! When unblame ends in any way, even by `kill -9`, the system closes that
//! pipe. The guard then stops every group still on its list, removes the
//! temporary folders on its list, and exits. The guard runs in a process group
//! of its own too, so that pressing Ctrl-C in the terminal stops unblame but
//! not the guard.
//!
//! What this does not cover:
//!
//! - If the guard itself is killed, nobody cleans up after unblame.
//! - A program that a service starts in a new process group of its own is
//!   not stopped.
//! - If unblame is killed in the moment between starting a service and
//!   telling the guard, that one service stays.

use std::collections::BTreeSet;
use std::io::{self, BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

/// The hidden command that runs the guard. It is not in the help text.
pub const COMMAND: &str = "internal-guard";

/// How long a service may take to stop after it is asked to, before it is
/// killed.
pub const STOP_WAIT: Duration = Duration::from_secs(5);

/// The start of the name of every temporary folder unblame makes.
pub const FOLDER_PREFIX: &str = "unblame-";

/// The guard process, seen from unblame.
pub struct Guard {
    process: Child,
    pipe: Mutex<Option<ChildStdin>>,
}

impl Guard {
    /// Starts the guard.
    pub fn start() -> io::Result<Self> {
        let mut process = Command::new(std::env::current_exe()?)
            .arg(COMMAND)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .process_group(0)
            .spawn()?;
        let pipe = process.stdin.take();
        Ok(Self {
            process,
            pipe: Mutex::new(pipe),
        })
    }

    /// Adds the process group of a service to the list.
    pub fn watch(&self, group: u32) -> io::Result<()> {
        self.tell(&format!("+group {group}"))
    }

    /// Takes a process group off the list, once it is stopped.
    pub fn forget(&self, group: u32) {
        // If this fails, the guard is gone, and cannot stop anything anyway.
        let _ = self.tell(&format!("-group {group}"));
    }

    /// Adds a temporary folder to the list. A path the guard cannot read
    /// back is not added, so that folder stays if unblame is killed.
    pub fn watch_folder(&self, path: &Path) -> io::Result<()> {
        match path.to_str() {
            Some(path) if !path.contains('\n') => self.tell(&format!("+folder {path}")),
            _ => Ok(()),
        }
    }

    /// Takes a temporary folder off the list, once it is removed.
    pub fn forget_folder(&self, path: &Path) {
        if let Some(path) = path.to_str() {
            // If this fails, the guard is gone.
            let _ = self.tell(&format!("-folder {path}"));
        }
    }

    fn tell(&self, line: &str) -> io::Result<()> {
        let mut pipe = self
            .pipe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pipe = pipe
            .as_mut()
            .ok_or_else(|| io::Error::other("the guard is stopped"))?;
        writeln!(pipe, "{line}")?;
        pipe.flush()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Closing the pipe tells the guard that unblame is done. Its list is
        // empty by now, so it exits at once.
        let pipe = self
            .pipe
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(pipe.take());
        let _ = self.process.wait();
    }
}

/// Runs the guard: reads the list from standard input until it closes, then
/// stops what is left.
pub fn run() {
    let mut groups = BTreeSet::new();
    let mut folders = BTreeSet::new();
    // A read error counts as the end, so that the guard still cleans up.
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let Some((what, value)) = line.split_once(' ') else {
            continue;
        };
        match what {
            "+group" => {
                groups.extend(value.parse::<u32>().ok());
            }
            "-group" => {
                if let Ok(group) = value.parse::<u32>() {
                    groups.remove(&group);
                }
            }
            "+folder" => {
                folders.insert(PathBuf::from(value));
            }
            "-folder" => {
                folders.remove(Path::new(value));
            }
            _ => {}
        }
    }
    stop_groups(&groups.into_iter().collect::<Vec<_>>());
    for folder in folders {
        if is_ours(&folder) {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

/// Asks every group to stop, waits up to [`STOP_WAIT`], then kills what is
/// left.
fn stop_groups(groups: &[u32]) {
    for &group in groups {
        signal(group, "TERM");
    }
    let deadline = Instant::now() + STOP_WAIT;
    while Instant::now() < deadline && groups.iter().any(|&group| signal(group, "0")) {
        thread::sleep(Duration::from_millis(50));
    }
    for &group in groups {
        signal(group, "KILL");
    }
}

/// Only removes a folder that unblame made: one in the temporary folder
/// whose name starts with [`FOLDER_PREFIX`].
fn is_ours(folder: &Path) -> bool {
    folder.parent() == Some(std::env::temp_dir().as_path())
        && folder
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(FOLDER_PREFIX))
}

/// Sends a signal to a whole process group. Returns whether the group
/// exists. The signal `0` only checks that.
///
/// The standard library cannot signal a group without unsafe code, so this
/// runs the system's `kill` program.
///
/// Groups 0 and 1 are refused: `kill -- -0` reaches unblame's own group, and
/// `kill -- -1` reaches every process the user owns. No service has them.
pub fn signal(group: u32, name: &str) -> bool {
    if group <= 1 {
        return false;
    }
    Command::new("kill")
        .args(["-s", name, "--", &format!("-{group}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_removes_its_own_folders() {
        let temp = std::env::temp_dir();
        assert!(is_ours(&temp.join("unblame-12-0")));
        assert!(!is_ours(&temp.join("other-12-0")));
        assert!(!is_ours(&temp.join("unblame-12-0").join("shop")));
        assert!(!is_ours(Path::new("/unblame-12-0")));
        assert!(!is_ours(Path::new("/")));
    }

    #[test]
    fn a_missing_group_is_not_there() {
        // Group ids are at most 4194304 on Linux.
        assert!(!signal(99_999_999, "0"));
    }

    #[test]
    fn never_signals_group_0_or_1() {
        // Both exist from the point of view of `kill`, so `true` here would
        // mean that the command ran.
        assert!(!signal(0, "0"));
        assert!(!signal(1, "0"));
    }
}
