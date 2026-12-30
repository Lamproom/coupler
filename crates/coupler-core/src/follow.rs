//! The lights following other lamps: a preset whose `when` names a trigger
//! goes on while it holds (Logbook on air), `[lights] off_when` turns them
//! off (Layover away or dark), and when the trigger ends the lights go
//! back to what they were before Coupler touched them.
//!
//! Triggers are names: `logbook.on-air` (recording, or another app has the
//! mic: a call), `logbook.recording`, `logbook.meeting`, `logbook.screen`,
//! `logbook.mic`, `logbook.dictating`, `layover.away` (the saver or the
//! dark), `layover.saver`, `layover.dark`, and `broker.asking` (a waiting
//! Signal Box grant / YubiKey touch). This file reads them from the two
//! lamps' JSON lines and Signal Box's asks folder, then decides what to do;
//! the daemon carries it out.

use crate::config::Config;
use crate::protocol::LightAction;
use std::collections::BTreeSet;
use std::path::Path;

/// Every trigger name Coupler knows.
pub const TRIGGERS: [&str; 10] = [
    "logbook.on-air",
    "logbook.recording",
    "logbook.meeting",
    "logbook.screen",
    "logbook.mic",
    "logbook.dictating",
    "layover.away",
    "layover.saver",
    "layover.dark",
    "broker.asking",
];

/// Which source a trigger comes from: `logbook`, `layover`, or `broker`.
pub fn source(trigger: &str) -> &str {
    trigger.split('.').next().unwrap_or_default()
}

/// Checks Signal Box's `$XDG_RUNTIME_DIR/broker/asks` directory for live ask files.
/// Stale files whose deadline passed by >30s or whose owner process exited are ignored.
pub fn active_broker_asks(
    dir: &Path,
    now_ms: u64,
    pid_alive: impl Fn(u32) -> bool,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let pid = v.get("pid").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        if pid == 0 {
            continue;
        }
        let approver = v.get("approver").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        let owner = if approver != 0 { approver } else { pid };
        if !pid_alive(owner) {
            continue;
        }
        if let Some(dl_str) = v.get("deadline").and_then(|x| x.as_str())
            && let Some(dl_ms) = parse_rfc3339_ms(dl_str)
            && now_ms > dl_ms.saturating_add(30_000)
        {
            continue;
        }
        out.insert("broker.asking".to_string());
        break;
    }
    out
}

/// Minimal RFC3339 timestamp parser returning Unix milliseconds.
fn parse_rfc3339_ms(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b' ') {
        return None;
    }
    let num = |i: usize, j: usize| s.get(i..j)?.parse::<i64>().ok();
    let y = num(0, 4)?;
    let mo = num(5, 7)?;
    let d = num(8, 10)?;
    let h = num(11, 13)?;
    let mi = num(14, 16)?;
    let sec = num(17, 19)?;
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let end = after_dot
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after_dot.len());
        rest = &after_dot[end..];
    }
    let offset_secs: i64 = if rest == "Z" || rest == "z" {
        0
    } else if let Some(sign) = rest.as_bytes().first().copied()
        && (sign == b'+' || sign == b'-')
        && rest.len() >= 6
        && rest.as_bytes()[3] == b':'
    {
        let oh: i64 = rest[1..3].parse().ok()?;
        let om: i64 = rest[4..6].parse().ok()?;
        let total = oh * 3600 + om * 60;
        if sign == b'+' { total } else { -total }
    } else {
        return None;
    };
    let days = days_from_civil(y, mo, d);
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec - offset_secs;
    u64::try_from(secs.checked_mul(1000)?).ok()
}

/// Howard Hinnant's civil-to-days conversion (days since 1970-01-01).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn classes(line: &str) -> Option<(Vec<String>, String)> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let class = match v.get("class") {
        Some(serde_json::Value::String(s)) => vec![s.clone()],
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|c| c.as_str().map(String::from))
            .collect(),
        _ => vec![],
    };
    let alt = v.get("alt").and_then(|a| a.as_str()).unwrap_or_default();
    Some((class, alt.to_string()))
}

/// The triggers a `logbook bar` line holds (`None`: not a lamp line).
pub fn logbook(line: &str) -> Option<BTreeSet<String>> {
    let (class, _) = classes(line)?;
    let has = |c: &str| class.iter().any(|x| x == c);
    let mut out = BTreeSet::new();
    for (c, t) in [
        ("recording", "logbook.recording"),
        ("meeting", "logbook.meeting"),
        ("screen", "logbook.screen"),
        ("dictating", "logbook.dictating"),
    ] {
        if has(c) {
            out.insert(t.to_string());
        }
    }
    if has("mic") || has("shared") {
        out.insert("logbook.mic".into());
    }
    if has("recording") || has("mic") || has("shared") {
        out.insert("logbook.on-air".into());
    }
    Some(out)
}

/// The triggers a `layover` watch lamp holds.
pub fn layover(line: &str) -> Option<BTreeSet<String>> {
    let (class, alt) = classes(line)?;
    let state = if alt.is_empty() {
        class.first().cloned().unwrap_or_default()
    } else {
        alt
    };
    let mut out = BTreeSet::new();
    match state.as_str() {
        "saver" => {
            out.insert("layover.saver".to_string());
            out.insert("layover.away".to_string());
        }
        "dark" => {
            out.insert("layover.dark".to_string());
            out.insert("layover.away".to_string());
        }
        _ => {}
    }
    Some(out)
}

/// What the triggers ask for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Want {
    #[default]
    Nothing,
    Off,
    Preset(String),
}

/// The lights before Coupler followed a trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Before {
    on: bool,
    preset: Option<String>,
}

#[derive(Debug, Default)]
pub struct Follow {
    want: Want,
    before: Option<Before>,
}

impl Follow {
    /// The triggers now active, the lights now: what to do, if anything.
    pub fn update(
        &mut self,
        cfg: &Config,
        active: &BTreeSet<String>,
        lights_on: bool,
        applied: Option<&str>,
    ) -> Option<LightAction> {
        let hit = |names: &[String]| names.iter().any(|n| active.contains(n));
        let want = if hit(&cfg.lights.off_when) {
            Want::Off
        } else if let Some(p) = cfg.preset.iter().find(|p| hit(&p.when)) {
            Want::Preset(p.name.clone())
        } else {
            Want::Nothing
        };
        if want == self.want {
            return None;
        }
        let was = std::mem::replace(&mut self.want, want.clone());
        if was == Want::Nothing {
            self.before = Some(Before {
                on: lights_on,
                preset: applied.map(String::from),
            });
        }
        match want {
            Want::Off => lights_on.then_some(LightAction::Off),
            Want::Preset(p) => Some(LightAction::Preset(p)),
            Want::Nothing => {
                let before = self.before.take()?;
                // Away ended: put them back only when asked to.
                if was == Want::Off && !cfg.lights.restore {
                    return None;
                }
                match (before.on, before.preset) {
                    (true, Some(p)) => Some(LightAction::Preset(p)),
                    (true, None) => Some(LightAction::On),
                    (false, _) => lights_on.then_some(LightAction::Off),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::parse(
            "[lights]\noff_when = [\"layover.away\"]\nrestore = true\n\
             [[light]]\nname = \"left\"\naddress = \"10.0.0.1\"\nrole = \"key\"\n\
             [[preset]]\nname = \"camera\"\nkey = 36\nwhen = [\"logbook.on-air\"]\n\
             [[preset]]\nname = \"evening\"\nkey = 14\n",
        )
        .unwrap()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reads_the_lamps() {
        let l =
            logbook(r#"{"text":"x","class":["recording","meeting"],"alt":"recording"}"#).unwrap();
        assert_eq!(
            l,
            set(&["logbook.meeting", "logbook.on-air", "logbook.recording"])
        );
        let l = logbook(r#"{"class":["mic"],"alt":"mic"}"#).unwrap();
        assert_eq!(l, set(&["logbook.mic", "logbook.on-air"]));
        assert!(
            logbook(r#"{"class":["dictating"]}"#)
                .unwrap()
                .contains("logbook.dictating")
        );
        assert!(
            !logbook(r#"{"class":["dictating"]}"#)
                .unwrap()
                .contains("logbook.on-air")
        );
        assert!(logbook(r#"{"class":["off"]}"#).unwrap().is_empty());
        assert!(logbook("nope").is_none());
        let l = layover(r#"{"text":"x","alt":"dark","class":"dark"}"#).unwrap();
        assert_eq!(l, set(&["layover.away", "layover.dark"]));
        assert!(
            layover(r#"{"alt":"armed","class":"armed"}"#)
                .unwrap()
                .is_empty()
        );
        for t in TRIGGERS {
            assert!(matches!(source(t), "logbook" | "layover" | "broker"));
        }
    }

    #[test]
    fn reads_broker_asks_dir() {
        let dir = std::env::temp_dir().join(format!("coupler-broker-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Live ask with future deadline.
        std::fs::write(
            dir.join("123.json"),
            r#"{"pid":123,"names":["KEY"],"deadline":"2026-12-30T21:00:00Z"}"#,
        )
        .unwrap();
        let now = parse_rfc3339_ms("2026-12-30T20:59:00Z").unwrap();
        assert!(active_broker_asks(&dir, now, |p| p == 123).contains("broker.asking"));
        assert!(active_broker_asks(&dir, now, |_| false).is_empty());
        // Expired by > 30s.
        let later = parse_rfc3339_ms("2026-12-30T21:01:00Z").unwrap();
        assert!(active_broker_asks(&dir, later, |p| p == 123).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_call_turns_them_on_and_back_off() {
        let c = cfg();
        let mut f = Follow::default();
        assert_eq!(f.update(&c, &set(&[]), false, None), None);
        assert_eq!(
            f.update(&c, &set(&["logbook.on-air"]), false, None),
            Some(LightAction::Preset("camera".into()))
        );
        // Still on air: nothing new.
        assert_eq!(
            f.update(&c, &set(&["logbook.on-air"]), true, Some("camera")),
            None
        );
        assert_eq!(
            f.update(&c, &set(&[]), true, Some("camera")),
            Some(LightAction::Off)
        );
    }

    #[test]
    fn a_call_from_evening_goes_back_to_evening() {
        let c = cfg();
        let mut f = Follow::default();
        f.update(&c, &set(&["logbook.on-air"]), true, Some("evening"));
        assert_eq!(
            f.update(&c, &set(&[]), true, Some("camera")),
            Some(LightAction::Preset("evening".into()))
        );
    }

    #[test]
    fn away_turns_them_off_and_restores() {
        let c = cfg();
        let mut f = Follow::default();
        assert_eq!(
            f.update(&c, &set(&["layover.away"]), true, Some("camera")),
            Some(LightAction::Off)
        );
        // Away wins over a call.
        assert_eq!(
            f.update(&c, &set(&["layover.away", "logbook.on-air"]), false, None),
            None
        );
        assert_eq!(
            f.update(&c, &set(&[]), false, None),
            Some(LightAction::Preset("camera".into()))
        );
        // Off already when away came: nothing to restore.
        let mut f = Follow::default();
        assert_eq!(f.update(&c, &set(&["layover.away"]), false, None), None);
        assert_eq!(f.update(&c, &set(&[]), false, None), None);
        // restore = false leaves them off.
        let mut c = cfg();
        c.lights.restore = false;
        let mut f = Follow::default();
        f.update(&c, &set(&["layover.away"]), true, Some("camera"));
        assert_eq!(f.update(&c, &set(&[]), false, None), None);
    }
}
