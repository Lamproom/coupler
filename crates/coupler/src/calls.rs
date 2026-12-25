//! The calendar check: asks Timetable for the agenda every
//! `[calls] poll_minutes`, hands the next call to the yard (which works out
//! who won't last it) and sends one notification per device per call.

use crate::daemon::{Shared, refresh, update};
use std::collections::HashSet;
use std::io::Read;
use std::time::{Duration, Instant};

/// Runs `argv` and returns its output, giving up after `timeout`.
fn output(argv: &[String], timeout: Duration) -> Result<String, String> {
    let (cmd, args) = argv.split_first().ok_or("[calls] command is empty")?;
    let mut child = std::process::Command::new(cmd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run {cmd}: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => return Err(format!("{cmd} exited with {status}")),
            Ok(None) if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{cmd} took longer than {}s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    }
    reader.join().map_err(|_| "reading the agenda failed".to_string())
}

pub fn run(d: Shared) {
    let mut notifier = crate::alerts::Notifier::new();
    // (device, call) pairs already told about.
    let mut told: HashSet<(String, String)> = HashSet::new();
    let mut last_error = String::new();
    loop {
        let cfg = d.lock().yard.config().clone();
        let every = Duration::from_secs(cfg.calls.poll_minutes.max(1) as u64 * 60);
        if !cfg.calls.enabled {
            update(&d, |y| y.set_call(None));
            std::thread::sleep(every);
            continue;
        }
        let now = coupler_core::now_ms();
        let lookahead = cfg.calls.lookahead_hours as u64 * 3_600_000;
        let call = output(&cfg.calls.command, Duration::from_secs(15))
            .and_then(|out| coupler_core::calls::next_call(&out, now, lookahead));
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
            st.yard.set_call(call);
            refresh(&mut st);
            st.yard.snapshot().calls
        };
        for w in warnings {
            if !told.insert((w.device.clone(), w.call.uid.clone())) || !cfg.battery.notify {
                continue;
            }
            let summary = coupler_core::bar::escape(&w.words(now));
            let body = format!(
                "About {} left. Charge it before the call.",
                coupler_core::forecast::words(w.hours_left)
            );
            if let Err(e) = notifier.send(&summary, &body, 1) {
                eprintln!("coupler: cannot notify: {e:#}");
            }
        }
        std::thread::sleep(every);
    }
}
