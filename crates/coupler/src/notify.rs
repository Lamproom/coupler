//! A little inotify, for the two things the daemon waits on without
//! polling: the config file changing and a hidraw node appearing in `/dev`.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::Duration;

pub struct Inotify {
    fd: OwnedFd,
}

/// One event: the watch it came from and the name in the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub wd: i32,
    pub name: String,
}

/// A file was written, created, moved or deleted in a watched directory.
pub const CHANGES: u32 = libc::IN_CLOSE_WRITE
    | libc::IN_CREATE
    | libc::IN_MOVED_TO
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM;

impl Inotify {
    pub fn new() -> io::Result<Inotify> {
        // SAFETY: a plain syscall; the descriptor is checked and owned.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Inotify {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    pub fn add(&self, dir: &Path, mask: u32) -> io::Result<i32> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: a valid C string and our descriptor.
        let wd = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c.as_ptr(), mask) };
        if wd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(wd)
    }

    /// Waits up to `timeout` (forever with `None`) and returns what
    /// happened; empty on a timeout.
    pub fn wait(&self, timeout: Option<Duration>) -> io::Result<Vec<Event>> {
        let ms = timeout
            .map(|t| t.as_millis().min(i32::MAX as u128) as i32)
            .unwrap_or(-1);
        let mut pfd = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd we own.
        let n = unsafe { libc::poll(&mut pfd, 1, ms) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted {
                Ok(vec![])
            } else {
                Err(e)
            };
        }
        if n == 0 {
            return Ok(vec![]);
        }
        let mut buf = [0u8; 4096];
        // SAFETY: reading into our buffer.
        let len = unsafe {
            libc::read(
                self.fd.as_raw_fd(),
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
            )
        };
        if len < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::WouldBlock {
                Ok(vec![])
            } else {
                Err(e)
            };
        }
        Ok(parse(&buf[..len as usize]))
    }
}

/// The events in a read from an inotify descriptor.
fn parse(mut b: &[u8]) -> Vec<Event> {
    const HEAD: usize = std::mem::size_of::<libc::inotify_event>();
    let mut out = vec![];
    while b.len() >= HEAD {
        let wd = i32::from_ne_bytes(b[0..4].try_into().unwrap_or_default());
        let len = u32::from_ne_bytes(b[12..16].try_into().unwrap_or_default()) as usize;
        let end = (HEAD + len).min(b.len());
        let name = &b[HEAD..end];
        let name = String::from_utf8_lossy(name.split(|c| *c == 0).next().unwrap_or_default());
        out.push(Event {
            wd,
            name: name.into_owned(),
        });
        b = &b[end..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sees_a_file_written() {
        let dir = std::env::temp_dir().join(format!("coupler-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ino = Inotify::new().unwrap();
        let wd = ino.add(&dir, CHANGES).unwrap();
        assert!(
            ino.wait(Some(Duration::from_millis(10)))
                .unwrap()
                .is_empty()
        );
        std::fs::write(dir.join("config.toml"), "x").unwrap();
        let ev = ino.wait(Some(Duration::from_secs(2))).unwrap();
        assert!(
            ev.iter().any(|e| e.wd == wd && e.name == "config.toml"),
            "{ev:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
