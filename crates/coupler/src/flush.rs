//! Dirty-page flush progress around `libc::syncfs` and bounded `statvfs`
//! filesystem usage queries for removable drives.

use coupler_core::drives::{
    FlushProgress, FlushTracker, parse_block_inflight, parse_block_written_bytes,
    sysfs_block_name_for,
};
use coupler_core::now_ms;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

fn read_written_bytes(disk: &str, part: Option<&str>) -> u64 {
    let path = match part {
        Some(p) => format!("/sys/block/{disk}/{p}/stat"),
        None => format!("/sys/block/{disk}/stat"),
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| parse_block_written_bytes(&s))
        .unwrap_or(0)
}

fn read_inflight(disk: &str) -> u64 {
    std::fs::read_to_string(format!("/sys/block/{disk}/inflight"))
        .ok()
        .map(|s| parse_block_inflight(&s))
        .unwrap_or(0)
}

/// Resolves `(disk, Option<part>)` for a device node, canonicalizing symlinks
/// such as `/dev/mapper/luks-*` to `/dev/dm-0` when needed.
pub fn resolve_sysfs_name(dev: &str) -> Option<(String, Option<String>)> {
    if let Some(pair) = sysfs_block_name_for(dev) {
        return Some(pair);
    }
    let canon = std::fs::canonicalize(dev).ok()?;
    sysfs_block_name_for(canon.to_str()?)
}

/// Runs `syncfs()` on `mount_point` on a worker thread, polling block write
/// counters every 200 ms and reporting honest throughput/in-flight progress.
pub fn sync_with_progress(
    mount_point: &str,
    sysfs: Option<(&str, Option<&str>)>,
    mut on_progress: impl FnMut(FlushProgress),
) -> Result<(), String> {
    let cpath = CString::new(Path::new(mount_point).as_os_str().as_bytes())
        .map_err(|_| "invalid mount path".to_string())?;
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(format!(
            "cannot open {mount_point} to flush: {}",
            std::io::Error::last_os_error()
        ));
    }

    let start_written = sysfs
        .map(|(disk, part)| read_written_bytes(disk, part))
        .unwrap_or(0);
    let mut tracker = FlushTracker::new(now_ms(), start_written);
    on_progress(tracker.sample(
        now_ms(),
        start_written,
        sysfs.map(|(d, _)| read_inflight(d)).unwrap_or(0),
    ));

    let (tx, rx) = mpsc::channel::<Result<(), String>>();
    std::thread::spawn(move || {
        let rc = unsafe { libc::syncfs(fd) };
        let err = if rc == 0 {
            Ok(())
        } else {
            Err(format!(
                "syncfs failed: {}",
                std::io::Error::last_os_error()
            ))
        };
        unsafe {
            libc::close(fd);
        }
        let _ = tx.send(err);
    });

    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(res) => return res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let written = sysfs
                    .map(|(disk, part)| read_written_bytes(disk, part))
                    .unwrap_or(0);
                let inflight = sysfs.map(|(d, _)| read_inflight(d)).unwrap_or(0);
                on_progress(tracker.sample(now_ms(), written, inflight));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("sync worker exited unexpectedly".into());
            }
        }
    }
}

/// Queries `(total_bytes, used_bytes)` for a mounted filesystem with a short
/// timeout so a hung USB device never stalls the daemon scan loop.
pub fn statvfs_usage(mount_point: &str) -> Option<(u64, u64)> {
    let mp = mount_point.to_string();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let Ok(cpath) = CString::new(mp.as_bytes()) else {
            return;
        };
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut st) };
        if rc == 0 {
            let frsize = st.f_frsize as u64;
            let total = (st.f_blocks as u64).saturating_mul(frsize);
            let avail = (st.f_bavail as u64).saturating_mul(frsize);
            let used = total.saturating_sub(avail);
            let _ = tx.send((total, used));
        }
    });
    rx.recv_timeout(Duration::from_millis(400)).ok()
}
