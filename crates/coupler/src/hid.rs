//! The headset's base station over hidraw (see `coupler_core::headset`).
//!
//! One thread holds the status interface open and blocks in `poll` on it.
//! Every status report that arrives counts, whoever asked for it; the thread
//! asks itself only when none came in `headset.poll_seconds`. A report that
//! is not a status report (the base saying something changed) and a reading
//! that differs from the last one are both followed by an ask right away, so
//! a change is confirmed by a second reading before it is believed, without
//! waiting a whole interval. When the base is unplugged the thread sleeps
//! on inotify in `/dev` until a hidraw node appears.

use crate::daemon::{Shared, update};
use crate::notify::{self, Inotify};
use coupler_core::headset::{self, Reading};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Where the kernel lists the hidraw nodes.
pub const SYS: &str = "/sys/class/hidraw";

/// The status interface's node and the base's product id and name, from
/// sysfs.
pub fn find(sys: &Path) -> Option<(PathBuf, u16, &'static str)> {
    let mut entries: Vec<_> = std::fs::read_dir(sys).ok()?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    entries.into_iter().find_map(|e| {
        let uevent = std::fs::read_to_string(e.path().join("device/uevent")).ok()?;
        let (product, name) = headset::matches_uevent(&uevent)?;
        Some((Path::new("/dev").join(e.file_name()), product, name))
    })
}

fn open(node: &Path) -> io::Result<OwnedFd> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(node.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: a valid path; the descriptor is checked and owned.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn ask(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: writing two bytes from a static array.
    let n = unsafe {
        libc::write(
            fd.as_raw_fd(),
            headset::QUERY.as_ptr() as *const libc::c_void,
            headset::QUERY.len(),
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Waits up to `timeout` for a report. `Ok(None)` on a timeout.
fn read(fd: &OwnedFd, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd we own.
    let n = unsafe { libc::poll(&mut pfd, 1, timeout.as_millis().min(60_000) as i32) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted {
            Ok(None)
        } else {
            Err(e)
        };
    }
    if n == 0 {
        return Ok(None);
    }
    if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
        return Err(io::Error::from(io::ErrorKind::NotConnected));
    }
    let mut buf = [0u8; 128];
    // SAFETY: reading into our buffer.
    let len = unsafe {
        libc::read(
            fd.as_raw_fd(),
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len(),
        )
    };
    if len < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(e)
        };
    }
    Ok(Some(buf[..len as usize].to_vec()))
}

/// How soon to ask again to confirm a reading that changed.
const CONFIRM: Duration = Duration::from_millis(150);

/// How many asks in a row may go unanswered before the last reading no
/// longer counts.
const SILENT_ASKS: u32 = 3;

/// `[headset] enabled` and `poll_seconds`, as the config has them now.
fn settings(d: &Shared) -> (bool, Duration) {
    let st = d.lock();
    let h = &st.yard.config().headset;
    (h.enabled, Duration::from_secs(h.poll_seconds.max(1) as u64))
}

/// Follows one base station until it is unplugged (or cannot be read), or
/// the config turns the headset off.
fn follow(d: &Shared, node: &Path, name: &str) -> io::Result<()> {
    let fd = open(node)?;
    update(d, |y| y.base_station(Some(name)));
    eprintln!(
        "coupler: reading the {name} base station at {}",
        node.display()
    );
    let mut believed: Option<Reading> = None;
    let mut candidate: Option<Reading> = None;
    let mut next_ask = Instant::now();
    let mut heard = Instant::now();
    loop {
        let now = Instant::now();
        let (enabled, every) = settings(d);
        if !enabled {
            return Ok(());
        }
        // The base is plugged in but says nothing: whatever it said last
        // could be hours old.
        if believed.is_some() && now.duration_since(heard) > every * SILENT_ASKS + CONFIRM {
            eprintln!("coupler: the {name} base station stopped answering");
            believed = None;
            candidate = None;
            update(d, |y| y.headset_silent());
        }
        if now >= next_ask {
            ask(&fd)?;
            next_ask = now + every;
        }
        let wait = next_ask.saturating_duration_since(Instant::now());
        let Some(report) = read(&fd, wait.max(Duration::from_millis(10)))? else {
            continue;
        };
        let Some(r) = headset::parse(&report) else {
            // Something else from the base: it may have changed; look now.
            next_ask = Instant::now();
            continue;
        };
        heard = Instant::now();
        // Another program's ask counts as ours.
        next_ask = next_ask.max(Instant::now() + every);
        if believed == Some(r) {
            candidate = None;
            continue;
        }
        // The first reading is believed at once; a change needs a second
        // reading that agrees.
        if believed.is_none() || candidate == Some(r) {
            believed = Some(r);
            candidate = None;
            update(d, |y| y.headset(r));
        } else {
            candidate = Some(r);
            next_ask = Instant::now() + CONFIRM;
        }
    }
}

pub fn run(d: Shared) {
    let sys = Path::new(SYS);
    let ino = Inotify::new().ok();
    if let Some(i) = &ino {
        let _ = i.add(Path::new("/dev"), notify::CHANGES);
    }
    let mut was_present = false;
    loop {
        let seen = d.follow.generation();
        if !settings(&d).0 {
            d.follow.wait_changed(seen);
            continue;
        }
        match find(sys) {
            Some((node, _, name)) => {
                was_present = true;
                if let Err(e) = follow(&d, &node, name) {
                    eprintln!("coupler: {}: {e}", node.display());
                }
                update(&d, |y| y.base_station(None));
                // A node that is there but will not open (permissions):
                // do not spin.
                std::thread::sleep(Duration::from_secs(2));
            }
            None => {
                if was_present {
                    update(&d, |y| y.base_station(None));
                    was_present = false;
                }
                match &ino {
                    // Wake when /dev changes, and look again now and then
                    // in case an event was missed.
                    Some(i) => {
                        let _ = i.wait(Some(Duration::from_secs(300)));
                        // udev sets the node's permissions just after it
                        // appears.
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    None => std::thread::sleep(Duration::from_secs(10)),
                }
            }
        }
    }
}
