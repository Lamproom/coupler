//! Low-battery alerts: one notification per device per discharge, sent
//! through `org.freedesktop.Notifications` (Telegraph on this desk).
//!
//! A device is armed until it alerts. It alerts when it is connected, not
//! charging and at the lamp's amber or red (a low percent, or fewer than
//! `amber_hours` left). Then it stays quiet until it charges: seen
//! charging, or back with a higher percent than it alerted at (charged
//! while away). Reconnects alert nothing; they are in the drawer's Log.
//! The history keeps the disarmed devices, so a restart does not alert
//! again.

use crate::model::{Device, Kind, Level, Thresholds};

/// What to do about one device after a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Notify, and remember it alerted at this percent.
    Alert {
        percent: u8,
    },
    /// It charged: forget the alert.
    Rearm,
}

/// `alerted`: the percent it last alerted at this discharge, if it did.
pub fn step(d: &Device, t: &Thresholds, alerted: Option<u8>) -> Step {
    if d.kind == Kind::Lights || !d.connected {
        return Step::Nothing;
    }
    let Some(p) = d.battery_percent else {
        return Step::Nothing;
    };
    if let Some(at) = alerted {
        // Charged since: on the cable, or back fuller than it was.
        return if d.charging == Some(true) || p > at {
            Step::Rearm
        } else {
            Step::Nothing
        };
    }
    if d.level(t) >= Level::Amber {
        Step::Alert { percent: p }
    } else {
        Step::Nothing
    }
}

/// The notification: a summary and a body. Summary is plain text (per
/// org.freedesktop.Notifications); body is markup to most servers, so
/// untrusted device names are left plain in summary.
pub fn message(d: &Device, t: &Thresholds) -> (String, String) {
    let p = d.battery_percent.unwrap_or_default();
    let summary = format!("{} is at {p}%", d.name);
    let body = match d.hours_to_empty() {
        Some(h) if d.short(t) && p > t.amber => format!(
            "It won't last the day: about {} left. Charge it soon.",
            crate::forecast::words(h)
        ),
        Some(h) => format!("About {} left. Charge it soon.", crate::forecast::words(h)),
        None if p <= t.red => "Nearly empty. Charge it now.".into(),
        None => "Charge it soon.".into(),
    };
    (summary, body)
}

/// Its urgency: 2 (critical) at red, else 1 (normal).
pub fn urgency(d: &Device, t: &Thresholds) -> u8 {
    if d.level(t) == Level::Red { 2 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(p: u8, charging: Option<bool>) -> Device {
        Device {
            id: "bt:aa".into(),
            kind: Kind::Mouse,
            name: "MX <Master>".into(),
            connected: true,
            battery_percent: Some(p),
            charging,
            ..Default::default()
        }
    }

    #[test]
    fn once_per_discharge() {
        let t = Thresholds::default();
        assert_eq!(step(&mouse(40, Some(false)), &t, None), Step::Nothing);
        assert_eq!(
            step(&mouse(25, Some(false)), &t, None),
            Step::Alert { percent: 25 }
        );
        // Lower still, a reconnect, a restart: quiet.
        assert_eq!(step(&mouse(10, Some(false)), &t, Some(25)), Step::Nothing);
        assert_eq!(step(&mouse(25, None), &t, Some(25)), Step::Nothing);
        let mut away = mouse(20, None);
        away.connected = false;
        assert_eq!(step(&away, &t, Some(25)), Step::Nothing);
        // Charging re-arms, and so does coming back fuller.
        assert_eq!(step(&mouse(12, Some(true)), &t, Some(25)), Step::Rearm);
        assert_eq!(step(&mouse(90, None), &t, Some(25)), Step::Rearm);
        // Charging and low: no alert.
        assert_eq!(step(&mouse(5, Some(true)), &t, None), Step::Nothing);
    }

    #[test]
    fn short_on_time_alerts_too() {
        let t = Thresholds::default();
        let mut h = mouse(60, Some(false));
        h.hours_left = Some(5.0);
        assert_eq!(step(&h, &t, None), Step::Alert { percent: 60 });
        let (summary, body) = message(&h, &t);
        assert_eq!(summary, "MX <Master> is at 60%");
        assert_eq!(
            body,
            "It won't last the day: about 5 hours left. Charge it soon."
        );
        assert_eq!(urgency(&h, &t), 1);
        assert_eq!(urgency(&mouse(8, None), &t), 2);
        assert_eq!(
            message(&mouse(8, None), &t).1,
            "Nearly empty. Charge it now."
        );
    }
}
