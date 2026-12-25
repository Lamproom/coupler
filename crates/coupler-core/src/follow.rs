//! The lights following other lamps: a preset whose `when` names a trigger
//! goes on while it holds (Logbook on air), `[lights] off_when` turns them
//! off (Layover away or dark), and when the trigger ends the lights go
//! back to what they were before Coupler touched them.
//!
//! Triggers are names: `logbook.on-air` (recording, or another app has the
//! mic: a call), `logbook.recording`, `logbook.meeting`, `logbook.screen`,
//! `logbook.mic`, `logbook.dictating`, and `layover.away` (the saver or the
//! dark), `layover.saver`, `layover.dark`. This file reads them from the
//! two lamps' JSON lines and decides what to do; the daemon carries it out.

use crate::config::Config;
use crate::protocol::LightAction;
use std::collections::BTreeSet;

/// Every trigger name Coupler knows.
pub const TRIGGERS: [&str; 9] = [
    "logbook.on-air",
    "logbook.recording",
    "logbook.meeting",
    "logbook.screen",
    "logbook.mic",
    "logbook.dictating",
    "layover.away",
    "layover.saver",
    "layover.dark",
];

/// Which source a trigger comes from: `logbook` or `layover`.
pub fn source(trigger: &str) -> &str {
    trigger.split('.').next().unwrap_or_default()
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
            assert!(matches!(source(t), "logbook" | "layover"));
        }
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
