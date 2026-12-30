//! The headset's sidetone and EQ preset, set with `headsetcontrol`.
//!
//! One thread runs it, one run at a time, so nothing waits on USB but the
//! client that asked. A change waits [`SETTLE`] for a newer one first: a
//! dragged slider is one write (each is saved in the base station's flash),
//! and a sidetone and an EQ change that come together are one run. The
//! battery reader (`hid`) keeps its own handle on the node; `headsetcontrol`
//! only writes here, so neither takes the other's answers.

use crate::daemon::{Shared, update};
use coupler_core::headset::{self, Tuning, VENDOR};
use coupler_core::protocol::HeadsetAction;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

type Answer = Result<String, String>;

pub enum Cmd {
    Set(HeadsetAction, mpsc::Sender<Answer>),
    /// Look again whether `headsetcontrol` is installed.
    Look,
}

/// How long a change waits for a newer one.
const SETTLE: Duration = Duration::from_millis(200);
/// How long newer ones may keep it waiting.
const SETTLE_MOST: Duration = Duration::from_secs(1);
/// The longest one run may take before it is stopped.
const RUN: Duration = Duration::from_secs(5);

const TOOL: &str = "headsetcontrol";

/// The newest of each setting asked for, and everyone waiting to hear.
#[derive(Default)]
struct Batch {
    want: Tuning,
    waiting: Vec<(HeadsetAction, mpsc::Sender<Answer>)>,
}

impl Batch {
    fn add(&mut self, action: HeadsetAction, reply: mpsc::Sender<Answer>) {
        match action {
            HeadsetAction::Sidetone(v) => self.want.sidetone = Some(v),
            HeadsetAction::Eq(slot) => self.want.eq = Some(slot),
        }
        self.waiting.push((action, reply));
    }
}

/// Collects changes until none came for `settle`, or for `most` in all.
fn gather(rx: &mpsc::Receiver<Cmd>, batch: &mut Batch, settle: Duration, most: Duration) {
    let end = Instant::now() + most;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        match rx.recv_timeout(settle.min(left)) {
            Ok(Cmd::Set(action, reply)) => batch.add(action, reply),
            Ok(Cmd::Look) => {}
            Err(_) => return,
        }
    }
}

/// Whether the headset can be set now.
fn ready(d: &Shared) -> Result<(), String> {
    match d.lock().yard.headset_link() {
        None => Err("no headset base station is plugged in".into()),
        Some((name, false)) => Err(format!("{name} is off or out of range")),
        Some((_, true)) => Ok(()),
    }
}

/// Sets what the batch wants with `run` (the arguments to `headsetcontrol`
/// in, its report out), keeps what worked and answers everyone waiting.
fn apply(d: &Shared, batch: Batch, run: impl Fn(&[String]) -> Answer) {
    let want = batch.want;
    let mut args = vec![];
    if let Some(v) = want.sidetone {
        args.extend(["-s".to_string(), v.to_string()]);
    }
    if let Some(slot) = want.eq {
        args.extend(["-p".to_string(), slot.to_string()]);
    }
    let report = ready(d).and_then(|()| run(&args));
    let said = |capability: &str| match &report {
        Ok(json) => headset::action_result(json, capability),
        Err(e) => Err(e.clone()),
    };
    let sidetone = want
        .sidetone
        .map(|v| said("CAP_SIDETONE").map(|()| v))
        .transpose();
    let eq = want
        .eq
        .map(|slot| said("CAP_EQUALIZER_PRESET").map(|()| slot))
        .transpose();
    let set = Tuning {
        sidetone: sidetone.clone().ok().flatten(),
        eq: eq.clone().ok().flatten(),
    };
    if set != Tuning::default() {
        let mut now = Tuning::default();
        update(d, |y| {
            now = Tuning {
                sidetone: set.sidetone.or(y.tuning().sidetone),
                eq: set.eq.or(y.tuning().eq),
            };
            y.set_tuning(now);
        });
        d.keep_tuning(now);
    }
    for (action, reply) in batch.waiting {
        let answer = match action {
            HeadsetAction::Sidetone(_) => sidetone.clone().map(|v| {
                format!(
                    "sidetone {}",
                    headset::sidetone_words(v.unwrap_or_default())
                )
            }),
            HeadsetAction::Eq(_) => eq
                .clone()
                .map(|s| format!("eq {}", headset::eq_words(s.unwrap_or_default()))),
        };
        let _ = reply.send(answer);
    }
}

/// Runs `headsetcontrol` on this base station: it refuses to set anything
/// without `-d` when it knows two of the devices plugged in.
fn headsetcontrol(args: &[String]) -> Answer {
    if !coupler_core::paths::on_path(TOOL) {
        return Err("sidetone and EQ need headsetcontrol, which is not installed".into());
    }
    let (_, product, _) = crate::hid::find(Path::new(crate::hid::SYS))
        .ok_or("no headset base station is plugged in")?;
    let mut argv = vec![
        TOOL.to_string(),
        "-d".into(),
        format!("{VENDOR:04x}:{product:04x}"),
        "-o".into(),
        "json".into(),
    ];
    argv.extend_from_slice(args);
    crate::calls::output(&argv, RUN)
}

fn look(d: &Shared) {
    let there = coupler_core::paths::on_path(TOOL);
    update(d, |y| y.set_can_tune(there));
}

pub fn run(d: Shared, rx: mpsc::Receiver<Cmd>) {
    look(&d);
    while let Ok(cmd) = rx.recv() {
        if let Cmd::Set(action, reply) = cmd {
            let mut batch = Batch::default();
            batch.add(action, reply);
            gather(&rx, &mut batch, SETTLE, SETTLE_MOST);
            apply(&d, batch, headsetcontrol);
        }
        look(&d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use coupler_core::headset::Reading;
    use std::cell::RefCell;

    fn linked(d: &Shared, linked: bool) {
        update(d, |y| {
            y.set_can_tune(true);
            y.base_station(Some("Arctis Nova Pro"));
            y.headset(Reading {
                linked,
                battery: linked.then_some(50),
                charging: false,
            });
        });
    }

    /// A drag is one write of where it ended, and everyone who asked hears
    /// what was set.
    #[test]
    fn a_drag_is_one_write() {
        let (tx, rx) = mpsc::channel();
        let mut replies = vec![];
        for action in [
            HeadsetAction::Sidetone(10),
            HeadsetAction::Sidetone(50),
            HeadsetAction::Eq(2),
            HeadsetAction::Sidetone(90),
        ] {
            let (reply, answer) = mpsc::channel();
            tx.send(Cmd::Set(action, reply)).unwrap();
            replies.push(answer);
        }
        let mut batch = Batch::default();
        gather(
            &rx,
            &mut batch,
            Duration::from_millis(20),
            Duration::from_secs(5),
        );
        let d = crate::daemon::test_shared();
        linked(&d, true);
        let runs = RefCell::new(vec![]);
        // The EQ preset is refused: only the sidetone is kept.
        apply(&d, batch, |args| {
            runs.borrow_mut().push(args.join(" "));
            Ok(r#"{"actions": [
                {"capability": "CAP_SIDETONE", "status": "success", "value": 90},
                {"capability": "CAP_EQUALIZER_PRESET", "status": "failure", "error_message": "no"}
            ]}"#
            .into())
        });
        assert_eq!(*runs.borrow(), ["-s 90 -p 2"]);
        let said: Vec<Answer> = replies.iter().map(|r| r.recv().unwrap()).collect();
        assert_eq!(said[0], Ok("sidetone 90 (high)".into()));
        assert_eq!(said[1], said[0]);
        assert_eq!(said[2], Err("headsetcontrol: no".into()));
        assert_eq!(said[3], said[0]);
        assert_eq!(
            d.lock().yard.devices()[0].tuning,
            Some(Tuning {
                sidetone: Some(90),
                eq: None
            })
        );
    }

    #[test]
    fn a_headset_that_is_off_is_left_alone() {
        let d = crate::daemon::test_shared();
        let ask = || {
            let (reply, answer) = mpsc::channel();
            let mut batch = Batch::default();
            batch.add(HeadsetAction::Sidetone(64), reply);
            apply(&d, batch, |_| panic!("ran headsetcontrol"));
            answer.recv().unwrap().unwrap_err()
        };
        assert!(ask().contains("no headset base station"));
        linked(&d, false);
        assert!(ask().contains("Arctis Nova Pro is off"));
        assert_eq!(d.lock().yard.tuning(), Tuning::default());
    }
}
