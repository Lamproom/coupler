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
/// Removable drive glyphs.
pub const DRIVE: &str = "\u{f02ca}";
pub const DRIVE_SD: &str = "\u{f07dc}";
pub const DRIVE_LOCK: &str = "\u{f033e}";

pub fn line(s: &Snapshot, lamp: Lamp, cfg: &crate::config::BarConfig) -> BarLine {
    match lamp {
        Lamp::Devices => devices(s, cfg),
        Lamp::Lights => lights(s, None),
        Lamp::LightsOn => lights(s, Some(true)),
        Lamp::LightsOff => lights(s, Some(false)),
        Lamp::Drives => drives(s),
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

fn drives(s: &Snapshot) -> BarLine {
    use crate::drives::VolumeState;
    if s.volumes.is_empty() {
        return BarLine {
            text: String::new(),
            class: vec!["empty".into()],
            alt: "empty".into(),
            tooltip: String::new(),
            percentage: None,
        };
    }
    let blocked: usize = s
        .volumes
        .iter()
        .filter(|v| v.state == VolumeState::EjectBlocked)
        .map(|v| v.blockers.len().max(1))
        .sum();
    let flushing = s.volumes.iter().find(|v| v.state == VolumeState::Flushing);
    let locked = s
        .volumes
        .iter()
        .filter(|v| matches!(v.state, VolumeState::Locked | VolumeState::HeldWhileLocked))
        .count();
    let has_error = s.volumes.iter().any(|v| v.state == VolumeState::Error);
    let mounted = s.volumes.iter().filter(|v| v.is_mounted()).count();
    let any_sd = s
        .volumes
        .iter()
        .any(|v| v.connection_bus == "sdio" || v.device.contains("mmcblk"));
    let glyph = if blocked == 0 && flushing.is_none() && locked > 0 && mounted == 0 {
        DRIVE_LOCK
    } else if any_sd {
        DRIVE_SD
    } else {
        DRIVE
    };

    let (class, alt, percentage, text) = if blocked > 0 {
        (
            vec!["red".into(), "blocked".into()],
            "blocked".into(),
            None,
            format!("{glyph} {blocked}"),
        )
    } else if let Some(v) = flushing {
        let text = match v.flush.as_ref().filter(|f| f.rate_bps > 0.0) {
            Some(f) => format!("{glyph} {}", crate::drives::format_rate(f.rate_bps)),
            None => glyph.to_string(),
        };
        (
            vec!["amber".into(), "flushing".into()],
            "flushing".into(),
            None,
            text,
        )
    } else if has_error {
        (
            vec!["red".into(), "error".into()],
            "error".into(),
            None,
            glyph.to_string(),
        )
    } else if locked > 0 {
        (
            vec!["amber".into(), "locked".into()],
            "locked".into(),
            None,
            format!("{glyph} {locked}"),
        )
    } else if mounted > 0 {
        let text = if mounted > 1 {
            format!("{glyph} {mounted}")
        } else {
            glyph.to_string()
        };
        (
            vec!["frost".into(), "mounted".into()],
            "mounted".into(),
            None,
            text,
        )
    } else {
        (
            vec!["quiet".into()],
            "quiet".into(),
            None,
            glyph.to_string(),
        )
    };

    let mut lines = vec![];
    for v in &s.volumes {
        let mut l = escape(&v.label);
        if v.size_bytes > 0 {
            l.push_str(&format!(" ({})", crate::drives::format_bytes(v.size_bytes)));
        }
        match v.state {
            VolumeState::EjectBlocked => {
                l.push_str(&format!(" - eject blocked ({} open)", v.blockers.len()));
            }
            VolumeState::Flushing => {
                if let Some(f) = &v.flush {
                    l.push_str(" - flushing");
                    if f.rate_bps > 0.0 {
                        l.push_str(&format!(" ({})", crate::drives::format_rate(f.rate_bps)));
                    }
                } else {
                    l.push_str(" - flushing");
                }
            }
            VolumeState::HeldWhileLocked => l.push_str(" - held while locked"),
            VolumeState::Locked => l.push_str(" - encrypted (locked)"),
            VolumeState::Mounted => {
                if let Some(mp) = &v.mount_point {
                    l.push_str(&format!(" - {}", escape(mp)));
                } else {
                    l.push_str(" - mounted");
                }
            }
            VolumeState::Unmounted => l.push_str(" - unmounted"),
            VolumeState::Error => {
                if let Some(e) = &v.error {
                    l.push_str(&format!(" - error: {}", escape(e)));
                } else {
                    l.push_str(" - error");
                }
            }
        }
        lines.push(l);
    }
    lines.push("Click to manage · Right-click to eject".into());
    BarLine {
        text,
        class,
        alt,
        tooltip: lines.join("\n"),
        percentage,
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
        Lamp::LightsOn | Lamp::LightsOff | Lamp::Drives => "",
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
        assert_eq!(offline(Lamp::Drives).text, "");
    }

    #[test]
    fn the_drives_lamp() {
        use crate::drives::{FlushProgress, OpenHandle, Volume, VolumeState};
        let cfg = crate::config::BarConfig::default();
        let mut s = snap(vec![], None, Level::Quiet);
        // Empty stays invisible.
        assert_eq!(line(&s, Lamp::Drives, &cfg).text, "");
        s.volumes = vec![Volume {
            id: "uuid:1".into(),
            label: "SANDISK & CO".into(),
            device: "/dev/sdb1".into(),
            size_bytes: 32 * 1024 * 1024 * 1024,
            mount_point: Some("/media/SANDISK".into()),
            state: VolumeState::Mounted,
            ..Default::default()
        }];
        let l = line(&s, Lamp::Drives, &cfg);
        assert_eq!(l.class, vec!["frost", "mounted"]);
        assert!(l.tooltip.contains("SANDISK &amp; CO"));
        assert!(l.tooltip.contains("/media/SANDISK"));

        s.volumes[0].state = VolumeState::Flushing;
        s.volumes[0].flush = Some(FlushProgress {
            bytes_flushed: 12_000_000,
            rate_bps: 38_000_000.0,
            inflight_ios: 4,
            ..Default::default()
        });
        let l = line(&s, Lamp::Drives, &cfg);
        assert_eq!(l.class, vec!["amber", "flushing"]);
        assert_eq!(l.percentage, None);
        assert!(l.text.contains("38.0 MB/s"));
        assert!(l.tooltip.contains("flushing (38.0 MB/s)"));

        s.volumes[0].state = VolumeState::EjectBlocked;
        s.volumes[0].blockers = vec![OpenHandle {
            pid: 4120,
            app: "kitty".into(),
            ..Default::default()
        }];
        let l = line(&s, Lamp::Drives, &cfg);
        assert_eq!(l.class, vec!["red", "blocked"]);
        assert!(l.text.contains('1'));
        assert!(l.tooltip.contains("eject blocked (1 open)"));
    }
}
