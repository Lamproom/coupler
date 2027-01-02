//! Polls `yard peers --json` for a configured Switchyard peer (for example a
//! Steam Deck) and feeds its host battery into the yard.
//!
//! `yard peers --json` exits with code 1 whenever any peer is down while still
//! printing the full JSON array to stdout, so exit 1 with non-empty output is
//! parsed like exit 0.

use crate::daemon::{Shared, update};
use coupler_core::config::Config;
use coupler_core::deck::DeckReading;
use std::sync::mpsc;
use std::time::Duration;

const POLL_TIMEOUT: Duration = Duration::from_secs(10);

pub enum Cmd {
    Config(Box<Config>),
    Refresh,
}

/// Runs `argv` and extracts `peer`'s battery reading. Accepts exit code 1 with
/// non-empty stdout because `yard peers --json` exits 1 when any peer is down.
pub fn read_peer(
    argv: &[String],
    peer: &str,
    timeout: Duration,
) -> Result<Option<DeckReading>, String> {
    let (status, stdout) = crate::calls::output_status(argv, timeout)?;
    if status.success() || (status.code() == Some(1) && !stdout.trim().is_empty()) {
        coupler_core::deck::parse_peer(&stdout, peer)
    } else {
        let cmd = argv.first().map(String::as_str).unwrap_or("yard");
        Err(format!("{cmd} exited with {status}"))
    }
}

pub fn run(d: Shared, rx: mpsc::Receiver<Cmd>) {
    let mut cfg = d.lock().yard.config().deck.clone();
    let mut last_error = String::new();
    loop {
        let peer = cfg
            .enabled
            .then(|| cfg.peer.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .flatten()
            .map(String::from);
        let Some(peer) = peer else {
            last_error.clear();
            update(&d, |y| y.set_deck(None));
            match rx.recv() {
                Ok(Cmd::Config(c)) => cfg = c.deck,
                Ok(Cmd::Refresh) => {}
                Err(_) => return,
            }
            continue;
        };
        match read_peer(&cfg.command, &peer, POLL_TIMEOUT) {
            Ok(reading) => {
                last_error.clear();
                update(&d, |y| y.set_deck(reading));
            }
            Err(e) => {
                if e != last_error {
                    eprintln!("coupler: deck: {e}");
                    last_error = e;
                }
                update(&d, |y| y.set_deck(None));
            }
        }
        let wait = Duration::from_secs(cfg.poll_seconds.max(1) as u64);
        match rx.recv_timeout(wait) {
            Ok(Cmd::Config(c)) => cfg = c.deck,
            Ok(Cmd::Refresh) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Vec<String> {
        vec!["sh".into(), "-c".into(), script.into()]
    }

    #[test]
    fn accepts_exit_zero_and_exit_one_with_json() {
        let up = sh(
            r#"printf '[{"name":"deck","state":"up","summary":{"health":{"battery":{"percent":42,"charging":true}}}}]'"#,
        );
        assert_eq!(
            read_peer(&up, "deck", Duration::from_secs(2)).unwrap(),
            Some(DeckReading {
                connected: true,
                battery_percent: Some(42),
                charging: Some(true),
            })
        );

        let down = sh(
            r#"printf '[{"name":"deck","state":"down","summary":{"health":{"battery":{"percent":99,"charging":true}}}}]'; exit 1"#,
        );
        assert_eq!(
            read_peer(&down, "deck", Duration::from_secs(2)).unwrap(),
            Some(DeckReading {
                connected: false,
                battery_percent: None,
                charging: None,
            })
        );

        let failed = sh("exit 1");
        assert!(
            read_peer(&failed, "deck", Duration::from_secs(2))
                .unwrap_err()
                .contains("exited with")
        );
    }
}
