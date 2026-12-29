//! Fail-closed 3-signal session lock detection for removable-drive auto-mount
//! safety. Because `bar_anchor::wm::session_locked()` is unsupported on Niri,
//! Coupler checks:
//! 1. `$XDG_RUNTIME_DIR/layover/lock.pid` (flock + `locked` line + live PID),
//! 2. `/proc/<pid>/status` scan for live (non-`Z`/`X`) locker binaries owned by
//!    the current effective UID (fail-closed if `/proc` is unreadable),
//! 3. `org.freedesktop.login1.Session` `LockedHint` (fail-closed on D-Bus error).

use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const LOCKERS: [&str; 5] = ["layover-lock", "hyprlock", "swaylock", "waylock", "gtklock"];

fn our_uid() -> u32 {
    unsafe { libc::geteuid() }
}

fn layover_lock_file() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("layover/lock.pid")
}

/// Parses Layover's `<pid>\nlocked\n` lock file format.
pub fn parse_layover_lock(text: &str) -> Option<(u32, bool)> {
    let mut lines = text.lines();
    let pid = lines
        .next()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&p| p > 0)?;
    let locked = lines.next().is_some_and(|l| l.trim() == "locked");
    Some((pid, locked))
}

/// Returns true if `/proc/<pid>/status` belongs to a live (non-zombie,
/// non-dead) process matching effective `uid` and one of `LOCKERS` (or
/// `layover-lock` when `exact_name` is set).
fn status_matches_live_locker(status: &str, uid: u32, exact_name: Option<&str>) -> bool {
    let field = |key: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
            .map(str::trim)
    };
    let Some(name) = field("Name") else {
        return false;
    };
    let name_ok = match exact_name {
        Some(expected) => name == expected,
        None => LOCKERS.contains(&name),
    };
    if !name_ok {
        return false;
    }
    let alive = field("State").is_some_and(|s| !s.starts_with(['Z', 'X']));
    let effective = field("Uid").and_then(|u| u.split_whitespace().nth(1)?.parse::<u32>().ok());
    alive && effective == Some(uid)
}

/// Probes Layover's `lock.pid` safely (`O_NOFOLLOW | O_NONBLOCK`, owner check,
/// non-blocking shared `flock` probe, and live `/proc/<pid>/status` check).
fn layover_lock_file_locked(path: &Path, uid: u32) -> bool {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() || meta.uid() != uid {
        return false;
    }
    let fd = file.as_raw_fd();
    // An active locker holds an exclusive flock; LOCK_SH | LOCK_NB returns
    // EWOULDBLOCK while held.
    let rc = unsafe { libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) };
    if rc == 0 {
        let _ = unsafe { libc::flock(fd, libc::LOCK_UN) };
        return false;
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
        return false;
    }
    let mut text = String::new();
    if file.take(64).read_to_string(&mut text).is_err() {
        return true;
    }
    let Some((pid, locked)) = parse_layover_lock(&text) else {
        return false;
    };
    if !locked {
        return false;
    }
    fs::read_to_string(format!("/proc/{pid}/status"))
        .is_ok_and(|s| status_matches_live_locker(&s, uid, Some("layover-lock")))
}

/// Scans `/proc` for live lock-screen processes owned by the current effective
/// UID. Returns `true` (fail closed) if `/proc` cannot be read.
fn proc_locker_running(uid: u32) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return true;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else {
            continue;
        };
        if !s.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(status) = fs::read_to_string(entry.path().join("status"))
            && status_matches_live_locker(&status, uid, None)
        {
            return true;
        }
    }
    false
}

/// Evaluates all 3 lock signals fail-closed.
pub fn is_locked(conn: Option<&zbus::Connection>, session_path: Result<Option<&str>, ()>) -> bool {
    let uid = our_uid();
    if layover_lock_file_locked(&layover_lock_file(), uid) {
        return true;
    }
    if proc_locker_running(uid) {
        return true;
    }
    match (conn, session_path) {
        (Some(c), Ok(Some(sp))) => crate::dbus::login1_locked_hint(c, sp).unwrap_or(true),
        (Some(_), Ok(None)) => false,
        (Some(_), Err(())) | (None, _) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn missing_bus_or_session_lookup_error_fails_closed() {
        assert!(is_locked(None, Ok(None)));
        assert!(is_locked(None, Err(())));
    }

    #[test]
    fn parses_layover_lock_format() {
        assert_eq!(parse_layover_lock("42\nlocked\n"), Some((42, true)));
        assert_eq!(parse_layover_lock("42\n"), Some((42, false)));
        assert_eq!(parse_layover_lock("0\nlocked\n"), None);
        assert_eq!(parse_layover_lock(""), None);
    }

    #[test]
    fn skips_zombie_and_dead_lockers_and_checks_effective_uid() {
        let live = "Name:\tlayover-lock\nState:\tS (sleeping)\nUid:\t1000\t1000\t1000\t1000\n";
        let zombie = "Name:\tlayover-lock\nState:\tZ (zombie)\nUid:\t1000\t1000\t1000\t1000\n";
        let dead = "Name:\tlayover-lock\nState:\tX (dead)\nUid:\t1000\t1000\t1000\t1000\n";
        let other = "Name:\tlayover-lock\nState:\tS (sleeping)\nUid:\t1000\t0\t0\t0\n";
        assert!(status_matches_live_locker(live, 1000, Some("layover-lock")));
        assert!(!status_matches_live_locker(
            zombie,
            1000,
            Some("layover-lock")
        ));
        assert!(!status_matches_live_locker(
            dead,
            1000,
            Some("layover-lock")
        ));
        assert!(!status_matches_live_locker(
            other,
            1000,
            Some("layover-lock")
        ));
        let hypr = "Name:\thyprlock\nState:\tS (sleeping)\nUid:\t1000\t1000\t1000\t1000\n";
        assert!(status_matches_live_locker(hypr, 1000, None));
        assert!(!status_matches_live_locker(
            hypr,
            1000,
            Some("layover-lock")
        ));
    }

    #[test]
    fn unheld_lock_file_is_not_locked() {
        let path = std::env::temp_dir().join(format!("coupler-lock-test-{}", std::process::id()));
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{}\nlocked", std::process::id()).unwrap();
        drop(f);
        assert!(!layover_lock_file_locked(&path, our_uid()));
        let _ = fs::remove_file(path);
    }
}
