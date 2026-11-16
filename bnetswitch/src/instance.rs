//! Single-instance guard for the TUI.
//!
//! Only one TUI may run at a time. A second copy can't bind the LFG bridge
//! port, so Enter in it switches accounts without ever renaming you in
//! Discord, and both copies kill Battle.net and rewrite its account order
//! (and our config.toml) from their own diverging in-memory state.
//!
//! The lock is a `flock` on a file in $XDG_RUNTIME_DIR. The kernel drops it
//! when the process exits, however it exits, so there is never a stale lock
//! to clean up. Rust opens files O_CLOEXEC, so the Battle.net/Wine processes
//! we spawn don't inherit it and keep it held after we quit.
//!
//! The holder writes its PID into the file, so a second launch can find it
//! and, inside tmux, jump to the pane it's running in instead of starting.
//!
//! `bnetswitch lfg-server` (the headless bridge) deliberately doesn't take
//! this lock: it is meant to be able to run next to the TUI.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Held for the life of the TUI. Dropping it releases the lock.
pub struct InstanceLock {
    _file: File,
}

pub enum Acquire {
    Acquired(InstanceLock),
    /// Another TUI holds the lock. The PID is None if it couldn't be read,
    /// e.g. we raced the holder between taking the lock and writing it.
    HeldBy(Option<u32>),
}

pub fn lock_path() -> Option<PathBuf> {
    let dir = dirs::runtime_dir().or_else(|| dirs::config_dir().map(|d| d.join("bnetswitch")))?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("bnetswitch-tui.lock"))
}

pub fn try_acquire(path: &Path) -> std::io::Result<Acquire> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        // Never truncate on open: before we hold the lock that would erase
        // the running instance's PID.
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => {
            file.set_len(0)?;
            writeln!(file, "{}", std::process::id())?;
            Ok(Acquire::Acquired(InstanceLock { _file: file }))
        }
        Err(TryLockError::WouldBlock) => {
            let mut contents = String::new();
            let _ = file.read_to_string(&mut contents);
            Ok(Acquire::HeldBy(contents.trim().parse().ok()))
        }
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// A tmux pane: its stable `%N` id (used as the target, so odd session
/// names can't break it) and a readable `session:window.pane` label.
#[derive(Debug, PartialEq)]
pub struct TmuxPane {
    pub id: String,
    pub label: String,
}

/// Find the tmux pane a process is running in, by matching the terminal on
/// its stdin against each pane's tty. None if it isn't in tmux (or tmux
/// isn't running / installed).
pub fn tmux_pane_of(pid: u32) -> Option<TmuxPane> {
    let tty = std::fs::read_link(format!("/proc/{pid}/fd/0")).ok()?;
    let tty = tty.to_str()?;
    if !tty.starts_with("/dev/") {
        return None;
    }
    let out = Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{pane_tty}\t#{pane_id}\t#{session_name}:#{window_index}.#{pane_index}",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    pane_for_tty(&String::from_utf8_lossy(&out.stdout), tty)
}

fn pane_for_tty(listing: &str, tty: &str) -> Option<TmuxPane> {
    listing.lines().find_map(|line| {
        let mut fields = line.splitn(3, '\t');
        let (pane_tty, id, label) = (fields.next()?, fields.next()?, fields.next()?);
        (pane_tty == tty).then(|| TmuxPane {
            id: id.to_string(),
            label: label.to_string(),
        })
    })
}

/// Move the current tmux client to `pane`: make it the active pane of its
/// window, the active window of its session, then switch to that session.
/// Only meaningful when we are inside tmux ourselves.
pub fn jump_to(pane: &TmuxPane) -> bool {
    let id = pane.id.as_str();
    Command::new("tmux")
        .args([
            "select-window", "-t", id, ";",
            "select-pane", "-t", id, ";",
            "switch-client", "-t", id,
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_lock_path(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "bnetswitch-{}-{}-{}.lock",
            name,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn second_acquire_is_refused_and_sees_holder_pid() {
        let path = temp_lock_path("refused");
        let first = match try_acquire(&path).unwrap() {
            Acquire::Acquired(lock) => lock,
            Acquire::HeldBy(_) => panic!("fresh lock should be acquired"),
        };
        match try_acquire(&path).unwrap() {
            Acquire::HeldBy(pid) => assert_eq!(pid, Some(std::process::id())),
            Acquire::Acquired(_) => panic!("second acquire must be refused"),
        }
        drop(first);
        assert!(matches!(try_acquire(&path).unwrap(), Acquire::Acquired(_)));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn refused_acquire_does_not_erase_holder_pid() {
        let path = temp_lock_path("keep-pid");
        let _first = match try_acquire(&path).unwrap() {
            Acquire::Acquired(lock) => lock,
            Acquire::HeldBy(_) => panic!("fresh lock should be acquired"),
        };
        for _ in 0..3 {
            assert!(matches!(try_acquire(&path).unwrap(), Acquire::HeldBy(Some(_))));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn finds_pane_by_tty() {
        let listing = "/dev/pts/3\t%1\tmain:1.0\n\
                       /dev/pts/10\t%7\tHOME:6.0\n\
                       /dev/pts/13\t%9\tlocal:2.0\n";
        assert_eq!(
            pane_for_tty(listing, "/dev/pts/10"),
            Some(TmuxPane { id: "%7".into(), label: "HOME:6.0".into() })
        );
        // Must not prefix-match /dev/pts/1 against /dev/pts/10.
        assert_eq!(pane_for_tty(listing, "/dev/pts/1"), None);
    }

    #[test]
    fn pane_label_keeps_odd_session_names() {
        let listing = "/dev/pts/4\t%2\tmy session: games.0:3.1\n";
        assert_eq!(
            pane_for_tty(listing, "/dev/pts/4").map(|p| p.label),
            Some("my session: games.0:3.1".into())
        );
    }
}
