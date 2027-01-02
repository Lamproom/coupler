//! Fail-closed session lock detection for removable-drive auto-mount safety.
//! Checks `bar_anchor::wm::session_locked()` first (immediately returning locked
//! when Roadbed or Hyprland reports `Ok(true)`). On `Err` or `Ok(false)`, falls
//! back fail-closed to 3 local signals:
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

/// Whether the session is locked, and what would announce that it no longer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockState {
    Unlocked,
    /// The active compositor reports the session is locked.
    Compositor,
    /// A lock screen is running: its exit is the unlock.
    Locker(u32),
    /// Only logind says so: its `LockedHint` signal is the unlock.
    Hint,
    /// Something could not be read, so it counts as locked.
    Unknown,
}

impl LockState {
    pub fn is_locked(self) -> bool {
        self != LockState::Unlocked
    }
}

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
fn layover_lock_file_state(path: &Path, uid: u32) -> LockState {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return LockState::Unlocked;
    };
    let Ok(meta) = file.metadata() else {
        return LockState::Unlocked;
    };
    if !meta.is_file() || meta.uid() != uid {
        return LockState::Unlocked;
    }
    let fd = file.as_raw_fd();
    // An active locker holds an exclusive flock; LOCK_SH | LOCK_NB returns
    // EWOULDBLOCK while held.
    let rc = unsafe { libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) };
    if rc == 0 {
        let _ = unsafe { libc::flock(fd, libc::LOCK_UN) };
        return LockState::Unlocked;
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
        return LockState::Unlocked;
    }
    let mut text = String::new();
    if file.take(64).read_to_string(&mut text).is_err() {
        return LockState::Unknown;
    }
    match parse_layover_lock(&text) {
        Some((pid, true))
            if fs::read_to_string(format!("/proc/{pid}/status"))
                .is_ok_and(|s| status_matches_live_locker(&s, uid, Some("layover-lock"))) =>
        {
            LockState::Locker(pid)
        }
        _ => LockState::Unlocked,
    }
}

/// Scans `/proc` for live lock-screen processes owned by the current effective
/// UID. `Unknown` (fail closed) if `/proc` cannot be read.
fn proc_locker_state(uid: u32) -> LockState {
    let Ok(entries) = fs::read_dir("/proc") else {
        return LockState::Unknown;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if let Ok(status) = fs::read_to_string(entry.path().join("status"))
            && status_matches_live_locker(&status, uid, None)
        {
            return LockState::Locker(pid);
        }
    }
    LockState::Unlocked
}

fn state_with(
    compositor_locked: bar_anchor::wm::Result<bool>,
    lock_file: impl FnOnce() -> LockState,
    proc_locker: impl FnOnce() -> LockState,
    conn: Option<&zbus::Connection>,
    session_path: Result<Option<&str>, ()>,
) -> LockState {
    if matches!(compositor_locked, Ok(true)) {
        return LockState::Compositor;
    }
    let file = lock_file();
    if file.is_locked() {
        return file;
    }
    let process = proc_locker();
    if process.is_locked() {
        return process;
    }
    match (conn, session_path) {
        (Some(c), Ok(Some(sp))) => match crate::dbus::login1_locked_hint(c, sp) {
            Ok(true) => LockState::Hint,
            Ok(false) => LockState::Unlocked,
            Err(_) => LockState::Unknown,
        },
        (Some(_), Ok(None)) => LockState::Unlocked,
        (Some(_), Err(())) | (None, _) => LockState::Unknown,
    }
}

/// Checks compositor lock state first, then falls back fail-closed to all 3
/// local signals.
pub fn state(conn: Option<&zbus::Connection>, session_path: Result<Option<&str>, ()>) -> LockState {
    let uid = our_uid();
    state_with(
        bar_anchor::wm::session_locked(),
        || layover_lock_file_state(&layover_lock_file(), uid),
        || proc_locker_state(uid),
        conn,
        session_path,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn missing_bus_or_session_lookup_error_fails_closed() {
        assert!(state(None, Ok(None)).is_locked());
        assert!(state(None, Err(())).is_locked());
        assert_eq!(
            state_with(
                Ok(false),
                || LockState::Unlocked,
                || LockState::Unlocked,
                None,
                Err(())
            ),
            LockState::Unknown
        );
    }

    #[test]
    fn compositor_lock_short_circuits_and_false_or_err_falls_back_fail_closed() {
        assert_eq!(
            state_with(
                Ok(true),
                || LockState::Locker(1),
                || LockState::Locker(2),
                None,
                Ok(None)
            ),
            LockState::Compositor
        );
        assert!(
            state_with(
                Ok(true),
                || LockState::Unlocked,
                || LockState::Unlocked,
                None,
                Ok(None)
            )
            .is_locked()
        );
        assert_eq!(
            state_with(
                Ok(false),
                || LockState::Locker(42),
                || LockState::Unlocked,
                None,
                Ok(None)
            ),
            LockState::Locker(42)
        );
        assert_eq!(
            state_with(
                Ok(false),
                || LockState::Unlocked,
                || LockState::Locker(99),
                None,
                Ok(None)
            ),
            LockState::Locker(99)
        );
        assert_eq!(
            state_with(
                Ok(false),
                || LockState::Unlocked,
                || LockState::Unlocked,
                None,
                Ok(None)
            ),
            LockState::Unknown
        );
        assert!(
            state_with(
                Ok(false),
                || LockState::Unlocked,
                || LockState::Unlocked,
                None,
                Ok(None)
            )
            .is_locked()
        );
        assert_eq!(
            state_with(
                Err(bar_anchor::WmError::NoCompositor),
                || LockState::Unlocked,
                || LockState::Unlocked,
                None,
                Ok(None)
            ),
            LockState::Unknown
        );
        assert!(
            state_with(
                Err(bar_anchor::WmError::NoCompositor),
                || LockState::Unlocked,
                || LockState::Unlocked,
                None,
                Ok(None)
            )
            .is_locked()
        );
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
        assert_eq!(
            layover_lock_file_state(&path, our_uid()),
            LockState::Unlocked
        );
        let _ = fs::remove_file(path);
    }
}
