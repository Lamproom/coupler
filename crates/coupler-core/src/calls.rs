//! Batteries checked against the calendar: Timetable's next call, and
//! whether the headset or the mouse will last it.
//!
//! Coupler asks `timetable agenda --json` (`[calls] command`) every
//! `[calls] poll_minutes`, keeps the next call that starts within
//! `lookahead_hours` (or the one running), and warns while there is still
//! time to charge: a device of a kind the config names that is connected,
//! discharging and has fewer hours of use left (its forecast) than it takes to
//! reach the end of the call.

use crate::model::{Device, Kind};
use serde::{Deserialize, Serialize};

/// A call on the calendar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Call {
    pub uid: String,
    pub title: String,
    /// Unix milliseconds.
    pub start: u64,
    pub end: u64,
}

/// A device that will not last a call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CallWarning {
    pub device: String,
    pub name: String,
    pub call: Call,
    /// Hours of use the device has left.
    pub hours_left: f64,
}

impl CallWarning {
    /// `Arctis Nova Pro won't last Standup at 09:30`.
    pub fn words(&self, now: u64) -> String {
        let t = crate::time::local(self.call.start);
        if self.call.start <= now {
            format!("{} won't last {}", self.name, self.call.title)
        } else {
            format!(
                "{} won't last {} at {:02}:{:02}",
                self.name, self.call.title, t.hour, t.minute
            )
        }
    }
}

#[derive(Deserialize)]
struct Day {
    #[serde(default)]
    events: Vec<Event>,
}

#[derive(Deserialize)]
struct Event {
    #[serde(default)]
    uid: String,
    #[serde(default)]
    title: String,
    start: f64,
    end: f64,
    #[serde(default)]
    all_day: bool,
    #[serde(default)]
    link: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

/// The next call in `timetable agenda --json`'s output: not all day, with a
/// meeting link or kind, running now or starting within `lookahead_ms`.
pub fn next_call(json: &str, now: u64, lookahead_ms: u64) -> Result<Option<Call>, String> {
    let days: Vec<Day> = serde_json::from_str(json).map_err(|e| format!("agenda: {e}"))?;
    Ok(days
        .into_iter()
        .flat_map(|d| d.events)
        .filter(|e| !e.all_day && (e.link.is_some() || e.kind.is_some()))
        .map(|e| Call {
            uid: e.uid,
            title: crate::sources::clean(&e.title),
            start: (e.start * 1000.0) as u64,
            end: (e.end * 1000.0) as u64,
        })
        .filter(|c| c.end > now && c.start <= now + lookahead_ms)
        .min_by_key(|c| c.start))
}

/// The devices that will not last `call`: of `kinds`, connected, not
/// charging, with fewer hours left than until its end.
pub fn warnings(
    devices: &[Device],
    call: Option<&Call>,
    kinds: &[Kind],
    now: u64,
) -> Vec<CallWarning> {
    let Some(call) = call else {
        return vec![];
    };
    let need = call.end.saturating_sub(now) as f64 / 3_600_000.0;
    devices
        .iter()
        .filter(|d| kinds.contains(&d.kind) && d.connected && d.charging != Some(true))
        .filter_map(|d| {
            let h = d.hours_to_empty()?;
            (h < need).then(|| CallWarning {
                device: d.id.clone(),
                name: d.name.clone(),
                call: call.clone(),
                hours_left: h,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENDA: &str = r#"[
      {"date": "2026-12-24", "events": [
        {"all_day": true, "end": 1798869600, "start": 1797832800, "title": "PTO", "uid": "a"},
        {"all_day": false, "end": 1798119900, "own": true, "start": 1798117200, "title": "Lunch", "uid": "b"},
        {"all_day": false, "end": 1798124400, "kind": "meet", "link": "https://meet.example/x",
         "start": 1798122600, "title": "Stand up", "uid": "c"},
        {"all_day": false, "end": 1798140000, "link": "https://zoom.example/y",
         "start": 1798136400, "title": "Review", "uid": "d"}
      ]}
    ]"#;

    const S: u64 = 1000;

    #[test]
    fn the_next_call() {
        let now = 1798110000 * S;
        let c = next_call(AGENDA, now, 4 * 3600 * S).unwrap().unwrap();
        assert_eq!(c.uid, "c");
        assert_eq!(c.start, 1798122600 * S);
        // Running: still the call.
        assert_eq!(
            next_call(AGENDA, 1798123000 * S, 0).unwrap().unwrap().uid,
            "c"
        );
        // Too far ahead.
        assert!(next_call(AGENDA, now, 3600 * S).unwrap().is_none());
        assert!(next_call("[]", now, 1).unwrap().is_none());
        assert!(next_call("nope", now, 1).is_err());
    }

    #[test]
    fn who_wont_last_it() {
        let call = Call {
            uid: "c".into(),
            title: "Stand up".into(),
            start: 2 * 3_600_000,
            end: 3 * 3_600_000,
        };
        let dev = |id: &str, kind, h, charging| Device {
            id: id.into(),
            kind,
            name: id.into(),
            connected: true,
            battery_percent: Some(30),
            charging: Some(charging),
            hours_left: h,
            ..Default::default()
        };
        let devices = vec![
            dev("headset", Kind::Headset, Some(2.5), false),
            dev("mouse", Kind::Mouse, Some(200.0), false),
            dev("pad", Kind::Controller, Some(0.5), false),
            dev("charging", Kind::Headset, Some(0.5), true),
            dev("unknown", Kind::Headset, None, false),
        ];
        let w = warnings(&devices, Some(&call), &[Kind::Headset, Kind::Mouse], 0);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].device, "headset");
        assert!(w[0].words(0).starts_with("headset won't last Stand up at "));
        assert!(warnings(&devices, None, &[Kind::Headset], 0).is_empty());
    }
}
