//! The calendar check: asks Timetable for the agenda every
//! `[calls] poll_minutes`, hands the next call to the yard (which works out
//! who won't last it) and sends one notification per device per call.

use crate::daemon::{Shared, refresh, update};
use std::collections::HashSet;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::process::Child;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
pub fn pidfd_open(pid: u32) -> Option<OwnedFd> {
    // SAFETY: plain syscall on our unreaped child pid; fd is checked >= 0.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) };
    if fd < 0 {
        None
    } else {
        Some(unsafe { OwnedFd::from_raw_fd(fd as i32) })
    }
}

#[cfg(not(target_os = "linux"))]
pub fn pidfd_open(_pid: u32) -> Option<OwnedFd> {
    None
}

fn set_nonblock(fd: RawFd) -> bool {
    // SAFETY: standard fcntl on a pipe fd we own.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0
}

/// Drains whatever bytes are currently ready on a non-blocking pipe.
/// Returns `false` once EOF or a fatal read error is reached.
fn drain_stdout(stdout: &mut impl Read, buf: &mut Vec<u8>) -> bool {
    let mut chunk = [0u8; 4096];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => return false,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
            Err(_) => return false,
        }
    }
}

fn wait_with_pidfd(
    cmd: &str,
    child: &mut Child,
    pidfd: OwnedFd,
    stdout: &mut std::process::ChildStdout,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, String), String> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut stdout_open = true;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{cmd} took longer than {}s", timeout.as_secs()));
        }
        let ms = left.as_millis().min(i32::MAX as u128) as i32;
        let mut pfds = [
            libc::pollfd {
                fd: if stdout_open { stdout.as_raw_fd() } else { -1 },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: polling two descriptors we own.
        let n = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, ms) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.to_string());
        }
        if n == 0 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{cmd} took longer than {}s", timeout.as_secs()));
        }
        if stdout_open && pfds[0].revents != 0 {
            stdout_open = drain_stdout(stdout, &mut buf);
        }
        if pfds[1].revents != 0 {
            if stdout_open {
                let _ = drain_stdout(stdout, &mut buf);
            }
            let status = child.wait().map_err(|e| e.to_string())?;
            let text = String::from_utf8(buf).map_err(|e| e.to_string())?;
            return Ok((status, text));
        }
    }
}

/// Runs `argv` and returns its exit status and stdout, giving up after `timeout`.
pub fn output_status(
    argv: &[String],
    timeout: Duration,
) -> Result<(std::process::ExitStatus, String), String> {
    let (cmd, args) = argv.split_first().ok_or("the command is empty")?;
    let mut child = std::process::Command::new(cmd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run {cmd}: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    if let Some(pidfd) = pidfd_open(child.id())
        && set_nonblock(stdout.as_raw_fd())
    {
        return wait_with_pidfd(cmd, &mut child, pidfd, &mut stdout, timeout);
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let res = stdout.read_to_string(&mut s).map(|_| s);
        let _ = tx.send(res);
    });
    match rx.recv_timeout(timeout) {
        Ok(res) => {
            let status = child.wait().map_err(|e| e.to_string())?;
            let text = res.map_err(|e| e.to_string())?;
            Ok((status, text))
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(format!("{cmd} took longer than {}s", timeout.as_secs()))
        }
    }
}

/// Runs `argv` and returns its output, giving up after `timeout`.
pub fn output(argv: &[String], timeout: Duration) -> Result<String, String> {
    let (status, text) = output_status(argv, timeout)?;
    if !status.success() {
        let cmd = argv.first().map(String::as_str).unwrap_or("command");
        return Err(format!("{cmd} exited with {status}"));
    }
    Ok(text)
}

pub fn run(d: Shared) {
    let mut notifier = crate::alerts::Notifier::new();
    // What was told already: the device, the call and when it starts (every
    // meeting of a series has the series' uid).
    let mut told: HashSet<(String, String, u64)> = HashSet::new();
    let mut last_error = String::new();
    loop {
        let cfg = d.lock().yard.config().clone();
        let every = Duration::from_secs(cfg.calls.poll_minutes.max(1) as u64 * 60);
        if !cfg.calls.enabled {
            if d.lock().yard.call().is_some() {
                update(&d, |y| y.set_call(None));
            }
            std::thread::sleep(every);
            continue;
        }
        let lookahead = cfg.calls.lookahead_hours as u64 * 3_600_000;
        let out = output(&cfg.calls.command, Duration::from_secs(15));
        let now = coupler_core::now_ms();
        let call = out.and_then(|out| coupler_core::calls::next_call(&out, now, lookahead));
        let call = match call {
            Ok(c) => {
                last_error.clear();
                c
            }
            Err(e) => {
                if e != last_error {
                    eprintln!("coupler: calendar: {e}");
                    last_error = e;
                }
                None
            }
        };
        let warnings = {
            let mut st = d.lock();
            st.yard.set_now(now);
            st.yard.set_call(call);
            refresh(&mut st);
            st.yard.call_warnings()
        };
        for w in warnings {
            let key = (w.device.clone(), w.call.uid.clone(), w.call.start);
            if !cfg.battery.notify || told.contains(&key) {
                continue;
            }
            let summary = w.words(now);
            let body = format!(
                "About {} left. Charge it before the call.",
                coupler_core::forecast::words(w.hours_left)
            );
            // One that did not get through is tried again next time.
            match notifier.send(&summary, &body, 1) {
                Ok(_) => {
                    told.insert(key);
                }
                Err(e) => eprintln!("coupler: cannot notify: {e:#}"),
            }
        }
        std::thread::sleep(every);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn output_captures_status_and_times_out() {
        let out = output(&argv(&["sh", "-c", "printf hello"]), Duration::from_secs(2)).unwrap();
        assert_eq!(out, "hello");
        let err = output(&argv(&["sh", "-c", "exit 7"]), Duration::from_secs(2)).unwrap_err();
        assert!(err.contains("7"), "{err}");
        let err = output(&argv(&["sh", "-c", "sleep 10"]), Duration::from_millis(120)).unwrap_err();
        assert!(err.contains("longer than"), "{err}");
    }
}
