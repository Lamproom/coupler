//! The lights following Logbook and Layover: one reader per lamp socket
//! (`logbook bar`'s subscription, `layover`'s watch), each line turned into
//! trigger names, and `coupler_core::follow` deciding what the lights do.
//! A source is only read while the config names one of its triggers.

use crate::daemon::Shared;
use coupler_core::follow::{self, Follow};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

fn runtime() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

type TriggerParser = fn(&str) -> Option<BTreeSet<String>>;

/// Where each source listens, what to ask and how to read its lines.
fn source(name: &str) -> Option<(PathBuf, &'static str, TriggerParser)> {
    match name {
        "logbook" => Some((
            runtime().join("logbook/logbook.sock"),
            "{\"cmd\":\"subscribe\",\"kind\":\"bar\"}\n",
            follow::logbook as fn(&str) -> Option<BTreeSet<String>>,
        )),
        "layover" => Some((
            runtime().join("layover/daemon.sock"),
            "{\"cmd\":\"watch\"}\n",
            follow::layover as fn(&str) -> Option<BTreeSet<String>>,
        )),
        _ => None,
    }
}

/// The sources the config's triggers name.
fn wanted(d: &Shared) -> BTreeSet<String> {
    let st = d.lock();
    let cfg = st.yard.config();
    cfg.preset
        .iter()
        .flat_map(|p| &p.when)
        .chain(&cfg.lights.off_when)
        .map(|t| follow::source(t).to_string())
        .collect()
}

/// Reads one source for as long as the config wants it, parking when no
/// trigger names it and reconnecting every 5 seconds while it is wanted
/// but not running.
fn reader(d: Shared, name: &'static str, tx: mpsc::Sender<(&'static str, BTreeSet<String>)>) {
    let Some((path, ask, parse)) = source(name) else {
        return;
    };
    loop {
        let seen = d.follow.generation();
        if !wanted(&d).contains(name) {
            d.follow.wait_changed(seen);
            continue;
        }
        if let Ok(mut s) = UnixStream::connect(&path)
            && s.write_all(ask.as_bytes()).is_ok()
        {
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { break };
                if let Some(t) = parse(&line)
                    && tx.send((name, t)).is_err()
                {
                    return;
                }
                if !wanted(&d).contains(name) {
                    break;
                }
            }
            // Gone: its triggers no longer hold.
            if tx.send((name, BTreeSet::new())).is_err() {
                return;
            }
        }
        d.follow.wait_changed_timeout(seen, Duration::from_secs(5));
    }
}

pub fn run(d: Shared) {
    let (tx, rx) = mpsc::channel();
    for name in ["logbook", "layover"] {
        let (d, tx) = (d.clone(), tx.clone());
        std::thread::spawn(move || reader(d, name, tx));
    }
    drop(tx);
    let mut by_source: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut f = Follow::default();
    for (name, triggers) in rx {
        if by_source.get(name) == Some(&triggers) {
            continue;
        }
        by_source.insert(name, triggers);
        let active: BTreeSet<String> = by_source.values().flatten().cloned().collect();
        let (cfg, lights) = {
            let st = d.lock();
            (st.yard.config().clone(), st.yard.lights())
        };
        if let Some(action) = f.update(&cfg, &active, lights.on, lights.applied.as_deref()) {
            eprintln!("coupler: lights follow {active:?}: {action:?}");
            d.lights_cmd(action);
        }
    }
}
