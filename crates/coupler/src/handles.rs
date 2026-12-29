//! `/proc` open-handle attribution for safe ejecting. Scans processes owned
//! by the current effective UID, maps open `cwd`, `root`, `fd/*`, and `maps`
//! entries back to a mount point by both path prefix and device id (`st_dev`,
//! catching Flatpak/bwrap mount namespaces), attributes child processes to an
//! unambiguous enclosing GUI window, and closes/signals blockers safely via
//! `pidfd_open` + `pidfd_send_signal` (preventing PID-reuse kills).

use coupler_core::drives::{HandleKind, OpenHandle, matches_mount};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

fn our_uid() -> u32 {
    unsafe { libc::geteuid() }
}

fn proc_uid(pid_dir: &Path) -> Option<u32> {
    let status = fs::read_to_string(pid_dir.join("status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().nth(1)?.parse().ok();
        }
    }
    None
}

fn proc_comm(pid_dir: &Path) -> String {
    fs::read_to_string(pid_dir.join("comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

fn proc_ppid(pid_dir: &Path) -> Option<u32> {
    let status = fs::read_to_string(pid_dir.join("status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("PPid:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

/// Checks `fdinfo/<n>` `flags:` (octal) for write mode (`O_WRONLY` = 1, `O_RDWR` = 2).
fn fd_is_write(pid_dir: &Path, fd_name: &str) -> bool {
    let Ok(info) = fs::read_to_string(pid_dir.join("fdinfo").join(fd_name)) else {
        return false;
    };
    for line in info.lines() {
        if let Some(rest) = line.strip_prefix("flags:") {
            let trimmed = rest.trim();
            if let Ok(flags) = u32::from_str_radix(trimmed, 8) {
                let accmode = flags & 3;
                return accmode == 1 || accmode == 2;
            }
        }
    }
    false
}

fn dev_major_minor(dev: u64) -> (u32, u32) {
    (libc::major(dev), libc::minor(dev))
}

fn maps_line_matches_dev(line: &str, target_mm: Option<(u32, u32)>) -> bool {
    let Some((tmaj, tmin)) = target_mm else {
        return false;
    };
    let Some(dev_col) = line.split_whitespace().nth(3) else {
        return false;
    };
    let Some((maj_s, min_s)) = dev_col.split_once(':') else {
        return false;
    };
    let (Ok(maj), Ok(min)) = (
        u32::from_str_radix(maj_s, 16),
        u32::from_str_radix(min_s, 16),
    ) else {
        return false;
    };
    maj == tmaj && min == tmin
}

fn window_index(windows: &[bar_anchor::wm::Window]) -> HashMap<u32, Vec<&bar_anchor::wm::Window>> {
    let mut map: HashMap<u32, Vec<&bar_anchor::wm::Window>> = HashMap::new();
    for w in windows {
        if let Some(p) = w.pid
            && p > 0
        {
            map.entry(p as u32).or_default().push(w);
        }
    }
    map
}

fn scan_pid(
    pid: u32,
    mp: &str,
    mp_dev: Option<u64>,
    uid: u32,
    win_by_pid: &HashMap<u32, Vec<&bar_anchor::wm::Window>>,
) -> Option<OpenHandle> {
    let pid_dir = Path::new("/proc").join(pid.to_string());
    if proc_uid(&pid_dir) != Some(uid) {
        return None;
    }
    let mp_mm = mp_dev.map(dev_major_minor);

    let mut best_kind: Option<HandleKind> = None;
    let mut best_path: Option<String> = None;
    let mut fd_count = 0usize;
    let mut write_count = 0usize;
    let mut record = |kind: HandleKind, path: String| {
        fd_count += 1;
        if kind.is_write() {
            write_count += 1;
        }
        let replace = match best_kind {
            None => true,
            Some(prev) => kind_priority(kind) > kind_priority(prev),
        };
        if replace {
            best_kind = Some(kind);
            best_path = Some(path);
        }
    };

    for (link, kind) in [("cwd", HandleKind::Cwd), ("root", HandleKind::Root)] {
        let lp = pid_dir.join(link);
        let dev_hit = mp_dev.is_some_and(|d| fs::metadata(&lp).is_ok_and(|m| m.dev() == d));
        let target = fs::read_link(&lp)
            .ok()
            .map(|t| t.to_string_lossy().into_owned())
            .unwrap_or_default();
        if dev_hit || matches_mount(&target, mp) {
            let shown = if target.is_empty() {
                mp.to_string()
            } else {
                target
                    .strip_suffix(" (deleted)")
                    .unwrap_or(&target)
                    .to_string()
            };
            record(kind, shown);
        }
    }

    if let Ok(fds) = fs::read_dir(pid_dir.join("fd")) {
        for fd_entry in fds.flatten() {
            let fd_name = fd_entry.file_name();
            let fd_path = fd_entry.path();
            let dev_hit =
                mp_dev.is_some_and(|d| fs::metadata(&fd_path).is_ok_and(|m| m.dev() == d));
            let target = fs::read_link(&fd_path)
                .ok()
                .map(|t| t.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !dev_hit && !matches_mount(&target, mp) {
                continue;
            }
            let is_w = fd_name.to_str().is_some_and(|n| fd_is_write(&pid_dir, n));
            let kind = if is_w {
                HandleKind::FdWrite
            } else {
                HandleKind::FdRead
            };
            let shown = if target.is_empty() {
                mp.to_string()
            } else {
                target
                    .strip_suffix(" (deleted)")
                    .unwrap_or(&target)
                    .to_string()
            };
            record(kind, shown);
        }
    }

    if let Ok(maps) = fs::read_to_string(pid_dir.join("maps")) {
        let mut seen_maps = HashSet::new();
        for line in maps.lines() {
            let path = line.find('/').map(|idx| line[idx..].trim()).unwrap_or("");
            if (maps_line_matches_dev(line, mp_mm) || (!path.is_empty() && matches_mount(path, mp)))
                && seen_maps.insert(path.to_string())
            {
                let shown = if path.is_empty() {
                    mp.to_string()
                } else {
                    path.strip_suffix(" (deleted)").unwrap_or(path).to_string()
                };
                record(HandleKind::Mmap, shown);
            }
        }
    }

    let (Some(kind), Some(path)) = (best_kind, best_path) else {
        return None;
    };

    let comm = proc_comm(&pid_dir);
    let wins = find_enclosing_windows(pid, win_by_pid);
    let (app, window_id, workspace) = match wins.as_slice() {
        [w] => {
            let app = if !w.app_id.is_empty() {
                w.app_id.clone()
            } else if !w.title.is_empty() {
                w.title.clone()
            } else {
                comm.clone()
            };
            let ws = if !w.workspace_name.is_empty() {
                Some(w.workspace_name.clone())
            } else if w.workspace_id > 0 {
                Some(format!("ws {}", w.workspace_id))
            } else {
                None
            };
            (app, Some(w.id.clone()), ws)
        }
        many if many.len() > 1 => {
            let app = if !many[0].app_id.is_empty() {
                many[0].app_id.clone()
            } else {
                comm.clone()
            };
            (app, None, Some(format!("{} windows", many.len())))
        }
        _ => (comm.clone(), None, None),
    };

    Some(OpenHandle {
        pid,
        comm,
        app,
        window_id,
        workspace,
        kind,
        path,
        write_count,
        fd_count,
    })
}

fn unescape_mountinfo(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn normalize_mount(mp: &str) -> &str {
    if mp == "/" {
        "/"
    } else {
        mp.trim_end_matches('/')
    }
}

fn mountinfo_has_mount(text: &str, mp: &str) -> bool {
    let want = normalize_mount(mp);
    text.lines().any(|line| {
        line.split(' ')
            .nth(4)
            .is_some_and(|raw| normalize_mount(&unescape_mountinfo(raw)) == want)
    })
}

/// Checks `/proc/self/mountinfo` to confirm `mp` is still an active mount
/// point so `st_dev` fallback never matches the root filesystem if the mount
/// directory outlived an unmount.
fn is_active_mount_point(mp: &str) -> bool {
    let Ok(text) = fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    mountinfo_has_mount(&text, mp)
}

/// Scans `/proc` for current-UID processes holding `mount_point` open.
pub fn scan(mount_point: &str) -> Vec<OpenHandle> {
    if mount_point.is_empty() || !is_active_mount_point(mount_point) {
        return vec![];
    }
    let self_pid = std::process::id();
    let uid = our_uid();
    let mp_dev = fs::metadata(mount_point).ok().map(|m| m.dev());
    if !is_active_mount_point(mount_point) {
        return vec![];
    }
    let windows = bar_anchor::wm::windows().unwrap_or_default();
    let win_by_pid = window_index(&windows);

    let Ok(entries) = fs::read_dir("/proc") else {
        return vec![];
    };

    let mut handles = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == 0 || pid == self_pid {
            continue;
        }
        if let Some(h) = scan_pid(pid, mount_point, mp_dev, uid, &win_by_pid) {
            handles.push(h);
        }
    }

    handles.sort_by(|a, b| {
        kind_priority(b.kind)
            .cmp(&kind_priority(a.kind))
            .then(b.write_count.cmp(&a.write_count))
            .then(a.app.to_lowercase().cmp(&b.app.to_lowercase()))
            .then(a.pid.cmp(&b.pid))
    });
    handles
}

fn kind_priority(k: HandleKind) -> u8 {
    match k {
        HandleKind::FdWrite => 4,
        HandleKind::Mmap => 3,
        HandleKind::FdRead => 2,
        HandleKind::Cwd => 1,
        HandleKind::Root => 0,
    }
}

/// Walks up the PPID chain (capped at 16 hops) to find enclosing GUI windows.
fn find_enclosing_windows<'a>(
    start_pid: u32,
    win_by_pid: &HashMap<u32, Vec<&'a bar_anchor::wm::Window>>,
) -> Vec<&'a bar_anchor::wm::Window> {
    let mut cur = start_pid;
    let mut visited = HashSet::new();
    for _ in 0..16 {
        if !visited.insert(cur) || cur <= 1 {
            break;
        }
        if let Some(wins) = win_by_pid.get(&cur) {
            return wins.clone();
        }
        let pid_dir = Path::new("/proc").join(cur.to_string());
        match proc_ppid(&pid_dir) {
            Some(p) if p != cur => cur = p,
            _ => break,
        }
    }
    vec![]
}

struct OwnedPidFd(libc::c_int);

impl Drop for OwnedPidFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

fn pidfd_open(pid: u32) -> Result<OwnedPidFd, String> {
    let rc = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::c_int, 0 as libc::c_uint) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Err("process already exited".into());
        }
        return Err(format!("pidfd_open failed for PID {pid}: {err}"));
    }
    Ok(OwnedPidFd(rc as libc::c_int))
}

fn pidfd_send_signal(pidfd: &OwnedPidFd, sig: libc::c_int) -> Result<(), String> {
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.0,
            sig,
            std::ptr::null::<libc::siginfo_t>(),
            0 as libc::c_uint,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(format!("cannot signal process: {err}"))
        }
    }
}

/// Closes an unambiguous enclosing GUI window or sends SIGTERM/SIGKILL via
/// `pidfd` ONLY after verifying that the exact pinned PID still belongs to
/// the current effective UID and still holds `mount_point` open.
pub fn close_verified_blocker(mount_point: &str, pid: u32, force: bool) -> Result<(), String> {
    if pid <= 1 || pid == std::process::id() {
        return Err("refusing to signal init or coupler itself".into());
    }
    if mount_point.is_empty() || !is_active_mount_point(mount_point) {
        return Err(format!("{mount_point} is no longer mounted"));
    }
    let pidfd = match pidfd_open(pid) {
        Ok(fd) => fd,
        Err(e) if e == "process already exited" => return Ok(()),
        Err(e) => return Err(e),
    };
    let uid = our_uid();
    let mp_dev = fs::metadata(mount_point).ok().map(|m| m.dev());
    if !is_active_mount_point(mount_point) {
        return Err(format!("{mount_point} is no longer mounted"));
    }
    let windows = bar_anchor::wm::windows().unwrap_or_default();
    let win_by_pid = window_index(&windows);
    let Some(handle) = scan_pid(pid, mount_point, mp_dev, uid, &win_by_pid) else {
        return Err(format!(
            "PID {pid} no longer holds {mount_point} open; refusing to signal it"
        ));
    };

    if force {
        return pidfd_send_signal(&pidfd, libc::SIGKILL);
    }

    let wins = find_enclosing_windows(pid, &win_by_pid);
    match wins.as_slice() {
        [w] => bar_anchor::wm::close(&bar_anchor::wm::WindowTarget::Id(w.id.clone()))
            .map_err(|e| format!("cannot close window for {}: {e}", handle.app)),
        many if many.len() > 1 => Err(format!(
            "{} shares {} windows on PID {pid}; close the window holding the drive or stop it explicitly",
            handle.app,
            many.len()
        )),
        _ => pidfd_send_signal(&pidfd, libc::SIGTERM),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_device_matching_uses_hex_major_minor() {
        let line = "7f000000-7f001000 r--p 00000000 08:11 1234 /media/USB/file";
        assert!(maps_line_matches_dev(line, Some((0x08, 0x11))));
        assert!(!maps_line_matches_dev(line, Some((0x08, 0x10))));
        assert!(!maps_line_matches_dev(line, None));
    }

    #[test]
    fn mountinfo_check_handles_escaped_spaces() {
        let text = "42 1 8:17 / /media/My\\040USB rw,nosuid - vfat /dev/sdb1 rw\n";
        assert!(mountinfo_has_mount(text, "/media/My USB"));
        assert!(mountinfo_has_mount(text, "/media/My USB/"));
        assert!(!mountinfo_has_mount(text, "/media/Other"));
    }
}
