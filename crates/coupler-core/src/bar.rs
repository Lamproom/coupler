//! The waybar lines: one JSON object per change, for `custom` modules with
//! `"return-type": "json"`.
//!
//! - The devices lamp shows the connected battery that runs out first, its
//!   glyph and percent, dim while all is well, frost while it charges, amber
//!   at `battery.amber` and red at `battery.red`.
//! - The lights lamp is a bulb, lit or not. `lights-on` and `lights-off`
//!   print it only in that state (an empty text hides the module), so a bar
//!   can keep the lit lamp in view and the unlit one in a drawer.

use crate::model::{Device, Level, Snapshot};
use crate::protocol::Lamp;
use serde::{Deserialize, Serialize};

/// What waybar reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct BarLine {
    pub text: String,
    pub class: Vec<String>,
    /// For `format-icons`.
    pub alt: String,
    pub tooltip: String,
    /// The battery percent for the devices lamp, for waybar's `{percentage}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percentage: Option<u8>,
}

/// Bluetooth, and Bluetooth off.
pub const BLUETOOTH: &str = "\u{f00af}";
pub const BLUETOOTH_OFF: &str = "\u{f00b2}";
/// A bulb, and a lit bulb.
pub const BULB: &str = "\u{f0335}";
pub const BULB_ON: &str = "\u{f06e8}";

pub fn line(s: &Snapshot, lamp: Lamp, cfg: &crate::config::BarConfig) -> BarLine {
    match lamp {
        Lamp::Devices => devices(s, cfg),
        Lamp::Lights => lights(s, None),
        Lamp::LightsOn => lights(s, Some(true)),
        Lamp::LightsOff => lights(s, Some(false)),
    }
}

fn percent(d: &Device) -> String {
    d.battery_percent
        .map(|p| format!("{p}%"))
        .unwrap_or_default()
}

fn devices(s: &Snapshot, cfg: &crate::config::BarConfig) -> BarLine {
    let lamp = s.lamp.as_deref().and_then(|id| s.device(id));
    let percentage = lamp.and_then(|d| d.battery_percent);
    let (text, mut class) = match lamp {
        Some(d) => {
            let pct = percent(d);
            let text = if cfg.show_percent && !pct.is_empty() {
                format!("{} {pct}", d.kind.glyph())
            } else {
                d.kind.glyph().to_string()
            };
            (text, vec![d.level(&s.thresholds).as_str().to_string()])
        }
        None if s.bluetooth == Some(false) => (BLUETOOTH_OFF.to_string(), vec!["quiet".into()]),
        None => (BLUETOOTH.to_string(), vec!["quiet".into()]),
    };
    // Something else that needs a charge colors the lamp too.
    if s.level > Level::Frost && !class.iter().any(|c| c == s.level.as_str()) {
        class = vec![s.level.as_str().to_string()];
    }
    if lamp.is_some_and(|d| d.charging == Some(true)) {
        class.push("charging".into());
    }
    if s.bluetooth == Some(false) {
        class.push("bluetooth-off".into());
    }
    BarLine {
        text,
        alt: class[0].clone(),
        class,
        tooltip: tooltip(s),
        percentage,
    }
}

fn tooltip(s: &Snapshot) -> String {
    let mut lines = vec![];
    let mut away = 0;
    for d in &s.devices {
        if d.kind == crate::model::Kind::Lights {
            continue;
        }
        if !d.connected {
            away += 1;
            continue;
        }
        let mut l = escape(&d.name);
        if d.battery_percent.is_some() {
            l += &format!("  {}", percent(d));
        }
        if d.charging == Some(true) {
            l += ", charging";
        }
        if let Some(h) = d.hours_left {
            l += &format!(", {} left", crate::forecast::words(h));
        }
        if d.short(&s.thresholds) && d.battery_percent.is_some_and(|p| p > s.thresholds.amber) {
            l += ", won't last the day";
        } else if d.level(&s.thresholds) >= Level::Amber {
            l += ", charge it soon";
        }
        lines.push(l);
    }
    if lines.is_empty() {
        lines.push("Nothing connected".into());
    }
    for w in &s.calls {
        lines.push(escape(&w.words(crate::now_ms())));
    }
    if let Some(c) = &s.pairing.confirm {
        lines.insert(
            0,
            format!(
                "{} asks: confirm passkey {} in the drawer",
                escape(&c.name),
                c.passkey
            ),
        );
    }
    if let Some(p) = &s.pairing.pin {
        lines.insert(
            0,
            format!("{} asks for a PIN in the drawer", escape(&p.name)),
        );
    }
    if let Some(a) = &s.adapter {
        use crate::model::AdapterState;
        match a.state {
            AdapterState::FirmwareStuck => {
                lines.insert(
                    0,
                    "UB500 Bluetooth firmware stuck; open drawer to reset".into(),
                );
            }
            AdapterState::OnboardConflict => {
                lines.insert(0, "Onboard MediaTek adapter active instead of UB500".into());
            }
            _ => {}
        }
    }
    if away > 0 {
        lines.push(format!("{away} more not connected",));
    }
    match s.bluetooth {
        Some(false) => lines.push("Bluetooth is off".into()),
        None => lines.push("Bluetooth is not running".into()),
        Some(true) => {}
    }
    if s.lights.configured > 0 {
        lines.push(lights_words(s));
    }
    lines.join("\n")
}

fn lights_words(s: &Snapshot) -> String {
    let l = &s.lights;
    if l.reachable == 0 {
        return "Key lights not answering".into();
    }
    match (l.on, &l.preset) {
        (true, Some(p)) => format!("Key lights on: {}", escape(p)),
        (true, None) => "Key lights on".into(),
        (false, _) => "Key lights off".into(),
    }
}

fn lights(s: &Snapshot, only: Option<bool>) -> BarLine {
    let l = &s.lights;
    let state = if l.on { "on" } else { "off" };
    let hidden = l.configured == 0 || only.is_some_and(|o| o != l.on);
    let mut class = vec![state.to_string()];
    if l.configured > 0 && l.reachable == 0 {
        class.push("unreachable".into());
    }
    let mut tip = lights_words(s);
    if l.on {
        tip.push_str("\nClick to turn them off");
    } else if let Some(p) = &l.default_preset {
        tip.push_str(&format!("\nClick for {}", escape(p)));
    }
    BarLine {
        text: if hidden {
            String::new()
        } else if l.on {
            BULB_ON.into()
        } else {
            BULB.into()
        },
        alt: state.into(),
        class,
        tooltip: tip,
        percentage: None,
    }
}

/// Waybar reads tooltips as Pango markup.
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// What the bar shows while the daemon is gone.
pub fn offline(lamp: Lamp) -> BarLine {
    let text = match lamp {
        Lamp::Devices => BLUETOOTH,
        Lamp::Lights => BULB,
        // Nobody knows whether the lights are on.
        Lamp::LightsOn | Lamp::LightsOff => "",
    };
    BarLine {
        text: text.into(),
        class: vec!["offline".into()],
        alt: "offline".into(),
        tooltip: "Coupler is not running".into(),
        percentage: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Lights, Thresholds};

    fn dev(id: &str, kind: Kind, p: Option<u8>, charging: Option<bool>) -> Device {
        Device {
            id: id.into(),
            kind,
            name: format!("{id} & co"),
            connected: true,
            battery_percent: p,
            charging,
            ..Default::default()
        }
    }

    fn snap(devices: Vec<Device>, lamp: Option<&str>, level: Level) -> Snapshot {
        Snapshot {
            devices,
            lamp: lamp.map(String::from),
            level,
            thresholds: Thresholds::default(),
            bluetooth: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn quiet_mouse() {
        let cfg = crate::config::BarConfig::default();
        let s = snap(
            vec![dev("m", Kind::Mouse, Some(85), Some(false))],
            Some("m"),
            Level::Quiet,
        );
        let l = line(&s, Lamp::Devices, &cfg);
        assert_eq!(l.text, format!("{} 85%", Kind::Mouse.glyph()));
        assert_eq!(l.percentage, Some(85));
        assert_eq!(l.class, vec!["quiet"]);
        assert_eq!(l.tooltip, "m &amp; co  85%");
        let hidden = crate::config::BarConfig {
            show_percent: false,
            ..cfg
        };
        let l = line(&s, Lamp::Devices, &hidden);
        assert_eq!(l.text, Kind::Mouse.glyph());
        assert_eq!(l.percentage, Some(85));
        assert_eq!(l.tooltip, "m &amp; co  85%");
    }

    #[test]
    fn low_and_charging() {
        let cfg = crate::config::BarConfig::default();
        let s = snap(
            vec![
                dev("m", Kind::Mouse, Some(20), Some(false)),
                dev("h", Kind::Headset, Some(50), Some(true)),
            ],
            Some("m"),
            Level::Amber,
        );
        let l = line(&s, Lamp::Devices, &cfg);
        assert_eq!(l.class, vec!["amber"]);
        assert!(l.tooltip.contains("m &amp; co  20%, charge it soon"));
        assert!(l.tooltip.contains("h &amp; co  50%, charging"));
        let s = snap(
            vec![dev("h", Kind::Headset, Some(50), Some(true))],
            Some("h"),
            Level::Frost,
        );
        let l = line(&s, Lamp::Devices, &cfg);
        assert_eq!(l.class, vec!["frost", "charging"]);
    }

    #[test]
    fn time_left_in_the_tooltip() {
        let cfg = crate::config::BarConfig::default();
        let mut h = dev("h", Kind::Headset, Some(75), Some(false));
        h.hours_left = Some(6.0);
        let mut m = dev("m", Kind::Mouse, Some(80), Some(false));
        m.hours_left = Some(24.0 * 19.0);
        let s = snap(vec![h, m], Some("h"), Level::Amber);
        let l = line(&s, Lamp::Devices, &cfg);
        assert_eq!(l.class, vec!["amber"]);
        assert!(
            l.tooltip
                .contains("h &amp; co  75%, 6 hours left, won't last the day"),
            "{}",
            l.tooltip
        );
        assert!(l.tooltip.ends_with("m &amp; co  80%, 19 days left"));
    }

    #[test]
    fn nothing_connected() {
        let cfg = crate::config::BarConfig::default();
        let mut s = snap(vec![], None, Level::Quiet);
        assert_eq!(line(&s, Lamp::Devices, &cfg).text, BLUETOOTH);
        s.bluetooth = Some(false);
        let l = line(&s, Lamp::Devices, &cfg);
        assert_eq!(l.text, BLUETOOTH_OFF);
        assert!(l.tooltip.contains("Bluetooth is off"));
    }

    #[test]
    fn the_lights_lamps() {
        let cfg = crate::config::BarConfig::default();
        let mut s = snap(vec![], None, Level::Quiet);
        // No lights configured: every light lamp hides.
        assert_eq!(line(&s, Lamp::Lights, &cfg).text, "");
        s.lights = Lights {
            configured: 2,
            reachable: 2,
            on: true,
            preset: Some("camera".into()),
            default_preset: Some("camera".into()),
            ..Default::default()
        };
        assert_eq!(line(&s, Lamp::LightsOn, &cfg).text, BULB_ON);
        assert_eq!(line(&s, Lamp::LightsOff, &cfg).text, "");
        assert_eq!(line(&s, Lamp::Lights, &cfg).class, vec!["on"]);
        assert!(
            line(&s, Lamp::Lights, &cfg)
                .tooltip
                .starts_with("Key lights on: camera")
        );
        s.lights.on = false;
        assert_eq!(line(&s, Lamp::LightsOn, &cfg).text, "");
        assert_eq!(line(&s, Lamp::LightsOff, &cfg).text, BULB);
        assert!(
            line(&s, Lamp::LightsOff, &cfg)
                .tooltip
                .ends_with("Click for camera")
        );
        s.lights.reachable = 0;
        assert_eq!(
            line(&s, Lamp::Lights, &cfg).class,
            vec!["off", "unreachable"]
        );
        assert_eq!(offline(Lamp::LightsOn).text, "");
    }
}
