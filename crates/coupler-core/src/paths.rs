//! Where Coupler keeps things. Every location can be moved with an
//! environment variable, which tests and development builds use to stay
//! away from an installed copy.

use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn xdg_config() -> PathBuf {
    env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
}

pub fn config_dir() -> PathBuf {
    env_dir("COUPLER_CONFIG_DIR").unwrap_or_else(|| xdg_config().join("coupler"))
}

/// The history and the logs.
pub fn state_dir() -> PathBuf {
    if let Some(d) = env_dir("COUPLER_STATE_DIR") {
        return d;
    }
    env_dir("XDG_STATE_HOME")
        .unwrap_or_else(|| home().join(".local/state"))
        .join("coupler")
}

/// The socket the daemon, the bar module, the drawer and the CLI share.
pub fn runtime_dir() -> PathBuf {
    if let Some(d) = env_dir("COUPLER_RUNTIME_DIR") {
        return d;
    }
    if let Some(d) = env_dir("XDG_RUNTIME_DIR") {
        return d.join("coupler");
    }
    let base = env_dir("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join(format!("coupler-{}", unsafe { libc::getuid() }))
}

/// Whether this process has a runtime folder of its own, not the login
/// session's: a test run or a sandbox. The user's `coupler.service` is not
/// this one's daemon, and none is started here unasked.
pub fn private_runtime() -> bool {
    if env_dir("COUPLER_RUNTIME_DIR").is_some() {
        return true;
    }
    let session = PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }));
    env_dir("XDG_RUNTIME_DIR").is_some_and(|d| d != session && session.is_dir())
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("coupler.sock")
}

/// Held (flock) by the running daemon.
pub fn lock_path() -> PathBuf {
    runtime_dir().join("daemon.lock")
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

/// Optional sibling file holding declarative desk scenes and camera presets.
pub fn rig_file() -> PathBuf {
    config_dir().join("rig.toml")
}

/// The user's stylesheet for the drawer, loaded over the
/// suite's look and `~/.config/bar-anchor/style.css`.
pub fn style_file() -> PathBuf {
    config_dir().join("style.css")
}

/// The history: battery readings and connection changes for
/// `history.keep_days`.
pub fn db_file() -> PathBuf {
    state_dir().join("history.db")
}

pub fn daemon_log() -> PathBuf {
    state_dir().join("daemon.log")
}

pub fn board_log() -> PathBuf {
    state_dir().join("board.log")
}

/// Creates a directory only this user can look into.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// A log past this size is rolled over to `<name>.1` when it is opened.
pub const LOG_MAX: u64 = 1024 * 1024;

/// Opens a log for appending, first moving it to `<name>.1` when it is over
/// [`LOG_MAX`], so logs never grow without bound.
pub fn open_log(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        private_dir(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_MAX) {
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        std::fs::rename(path, old)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

/// Whether `bin` (a name, or a path) is a program this process could run.
pub fn on_path(bin: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if bin.contains('/') {
        return std::path::Path::new(bin).is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let cand = dir.join(bin);
        cand.is_file()
            && std::fs::metadata(&cand)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
    })
}

/// Waybar's config directory.
pub fn waybar_dir() -> PathBuf {
    xdg_config().join("waybar")
}

/// Shows a path under the home directory as `~/...`.
pub fn tilde(p: &Path) -> String {
    match p.strip_prefix(home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

/// Linux names a running program's replaced binary `<path> (deleted)`.
const DELETED: &str = " (deleted)";

/// A program path as `/proc/self/exe` reports it, without the ` (deleted)`
/// Linux adds once the file was replaced, and whether it was.
pub fn split_deleted(p: &Path) -> (PathBuf, bool) {
    let s = p.to_string_lossy();
    match s.strip_suffix(DELETED) {
        Some(rest) => (PathBuf::from(rest), true),
        None => (p.to_path_buf(), false),
    }
}

/// This program's installed path, still right after an upgrade replaced
/// the file.
pub fn exe() -> Option<PathBuf> {
    std::env::current_exe().ok().map(|p| split_deleted(&p).0)
}

/// The binary this process runs was replaced on disk: an upgrade installed
/// a new one, and this process is the old code.
pub fn exe_replaced() -> bool {
    std::fs::read_link("/proc/self/exe").is_ok_and(|p| split_deleted(&p).1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_binaries() {
        assert_eq!(
            split_deleted(Path::new("/home/n/.local/bin/coupler (deleted)")),
            (PathBuf::from("/home/n/.local/bin/coupler"), true)
        );
        assert_eq!(
            split_deleted(Path::new("/usr/bin/coupler")),
            (PathBuf::from("/usr/bin/coupler"), false)
        );
        assert!(!exe_replaced());
    }

    #[test]
    fn logs_roll_over_past_the_limit() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("coupler-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = dir.join("daemon.log");
        open_log(&log).unwrap().write_all(b"small\n").unwrap();
        std::fs::write(&log, vec![b'x'; LOG_MAX as usize + 1]).unwrap();
        open_log(&log).unwrap().write_all(b"fresh\n").unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "fresh\n");
        assert!(dir.join("daemon.log.1").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
