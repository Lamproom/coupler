//! The SteelSeries Arctis Nova Pro Wireless base station over hidraw.
//!
//! The base is a USB sound card whose sink exists whether or not the headset
//! is on, so the audio side cannot tell. Its fifth HID interface answers a
//! two-byte status request (`06 b0`) with a report that says whether the
//! headset is linked, its battery in eighths and whether it charges on the
//! cable. Every reader of the hidraw node gets every report, so an answer to
//! another program's request (headsetcontrol's) counts too.
//!
//! The layout follows HeadsetControl's `steelseries_arctis_nova_pro_wireless.c`
//! and was checked against Nate's base station on 17 Dec 2026.
//!
//! Sidetone and the equalizer preset are set by running `headsetcontrol`,
//! which knows the write side of the protocol and saves the setting in the
//! base. This headset cannot report either back, so what Coupler shows is
//! what it last set ([`Tuning`]).

use serde::{Deserialize, Serialize};

/// SteelSeries.
pub const VENDOR: u16 = 0x1038;
/// The base stations Coupler knows: (product id, name).
pub const PRODUCTS: &[(u16, &str)] = &[
    (0x12e0, "Arctis Nova Pro"),
    // The Xbox edition speaks the same protocol.
    (0x12e5, "Arctis Nova Pro"),
];
/// The HID interface that answers status requests.
pub const INTERFACE: &str = "input4";
/// Asks for the status report.
pub const QUERY: [u8; 2] = [0x06, 0xb0];

/// `report[15]`.
const OFFLINE: u8 = 0x01;
const CABLE_CHARGING: u8 = 0x02;
/// `report[6]` counts up to this.
const BATTERY_MAX: u8 = 0x08;

/// What one status report says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    /// The headset is on and linked to the base.
    pub linked: bool,
    /// 0 to 100, in steps of 12.5 rounded. `None` while it is not linked.
    pub battery: Option<u8>,
    pub charging: bool,
}

/// Reads a status report; anything else the base sends (volume, chat mix)
/// is `None`.
pub fn parse(report: &[u8]) -> Option<Reading> {
    if report.len() < 16 || report[..2] != QUERY {
        return None;
    }
    let status = report[15];
    if status == OFFLINE {
        return Some(Reading {
            linked: false,
            battery: None,
            charging: false,
        });
    }
    let eighths = report[6].min(BATTERY_MAX) as u32;
    Some(Reading {
        linked: true,
        battery: Some(((eighths * 100 + 4) / BATTERY_MAX as u32) as u8),
        charging: status == CABLE_CHARGING,
    })
}

/// The base station's product id and name, when a hidraw node's
/// `device/uevent` is its status interface.
pub fn matches_uevent(uevent: &str) -> Option<(u16, &'static str)> {
    let mut id = None;
    let mut phys = None;
    for line in uevent.lines() {
        if let Some(v) = line.strip_prefix("HID_ID=") {
            id = Some(v.trim());
        } else if let Some(v) = line.strip_prefix("HID_PHYS=") {
            phys = Some(v.trim());
        }
    }
    // HID_ID=0003:00001038:000012E0: bus, vendor, product.
    let mut parts = id?.split(':');
    let (_bus, vendor, product) = (parts.next()?, parts.next()?, parts.next()?);
    let vendor = u32::from_str_radix(vendor, 16).ok()?;
    let product = u32::from_str_radix(product, 16).ok()?;
    if vendor != VENDOR as u32 || !phys?.ends_with(&format!("/{INTERFACE}")) {
        return None;
    }
    PRODUCTS.iter().find(|(p, _)| *p as u32 == product).copied()
}

/// `headsetcontrol`'s sidetone scale tops out here.
pub const SIDETONE_MAX: u8 = 128;

/// The base station's own equalizer presets, by slot: the word the CLI
/// takes and the name on the base's screen. (Slot 4 is its custom curve.)
pub const EQ_PRESETS: [(&str, &str); 4] = [
    ("flat", "Flat"),
    ("bass", "Bass Boost"),
    ("focus", "Focus"),
    ("smiley", "Smiley"),
];

/// What Coupler last set on the headset; `None` for what it never set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Tuning {
    /// 0 to [`SIDETONE_MAX`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidetone: Option<u8>,
    /// A slot of [`EQ_PRESETS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eq: Option<u8>,
}

impl Tuning {
    /// Without values this headset does not have (from a damaged history).
    pub fn valid(self) -> Tuning {
        Tuning {
            sidetone: self.sidetone.filter(|v| *v <= SIDETONE_MAX),
            eq: self.eq.filter(|s| (*s as usize) < EQ_PRESETS.len()),
        }
    }
}

/// The step the headset really plays for a sidetone level: it has four, and
/// `headsetcontrol` maps its 0 to 128 onto them.
pub fn sidetone_step(level: u8) -> &'static str {
    match level {
        0 => "off",
        1..=42 => "low",
        43..=85 => "medium",
        _ => "high",
    }
}

/// `64 (medium)`.
pub fn sidetone_words(level: u8) -> String {
    format!("{level} ({})", sidetone_step(level))
}

/// `focus (2)`.
pub fn eq_words(slot: u8) -> String {
    match EQ_PRESETS.get(slot as usize) {
        Some((word, _)) => format!("{word} ({slot})"),
        None => slot.to_string(),
    }
}

pub fn parse_sidetone(s: &str) -> Result<u8, String> {
    s.parse()
        .ok()
        .filter(|v| *v <= SIDETONE_MAX)
        .ok_or_else(|| format!("sidetone is 0 to {SIDETONE_MAX}, not `{s}`"))
}

/// An equalizer slot by number or name.
pub fn parse_eq(s: &str) -> Result<u8, String> {
    (0..EQ_PRESETS.len() as u8)
        .find(|i| s == i.to_string() || s.eq_ignore_ascii_case(EQ_PRESETS[*i as usize].0))
        .ok_or_else(|| {
            let names: Vec<&str> = EQ_PRESETS.iter().map(|(w, _)| *w).collect();
            format!("no EQ preset `{s}`: use 0 to 3, or {}", names.join(", "))
        })
}

/// Whether `headsetcontrol -o json` carried out the action `capability`
/// (`CAP_SIDETONE`). It exits 0 even when the headset refused, so only its
/// report says.
pub fn action_result(json: &str, capability: &str) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_str(json)
        .map_err(|_| "headsetcontrol gave an answer Coupler cannot read".to_string())?;
    let action = v["actions"]
        .as_array()
        .and_then(|a| a.iter().find(|a| a["capability"] == capability))
        .ok_or("headsetcontrol did not find the headset")?;
    if action["status"] == "success" {
        return Ok(());
    }
    Err(match action["error_message"].as_str() {
        Some(e) => format!("headsetcontrol: {}", crate::sources::clean(e)),
        None => "headsetcontrol could not set it".into(),
    })
}

/// The id the headset has in the public JSON.
pub fn device_id() -> String {
    format!("hid:{VENDOR:04x}:{:04x}", PRODUCTS[0].0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect()
    }

    /// Nate's base station with the headset off, 17 Dec 2026.
    #[test]
    fn headset_off() {
        let r = report(
            "06 b0 00 00 01 00 00 00 08 00 00 0a 05 00 04 01 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00",
        );
        assert_eq!(
            parse(&r),
            Some(Reading {
                linked: false,
                battery: None,
                charging: false
            })
        );
    }

    #[test]
    fn headset_on_and_charging() {
        let mut r = report(
            "06 b0 00 00 01 00 06 00 08 00 00 0a 05 00 04 08 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00",
        );
        assert_eq!(
            parse(&r),
            Some(Reading {
                linked: true,
                battery: Some(75),
                charging: false
            })
        );
        r[15] = 0x02;
        r[6] = 0x03;
        assert_eq!(
            parse(&r),
            Some(Reading {
                linked: true,
                battery: Some(38),
                charging: true
            })
        );
        r[6] = 0x08;
        assert_eq!(parse(&r).unwrap().battery, Some(100));
    }

    #[test]
    fn other_reports_are_not_status() {
        assert_eq!(parse(&report("07 45 64 64")), None);
        assert_eq!(parse(&report("06 b0 00")), None);
    }

    /// `/sys/class/hidraw/hidraw12/device/uevent` on Nate's desk.
    #[test]
    fn finds_the_status_interface() {
        let base = "DRIVER=hid-generic\nHID_ID=0003:00001038:000012E0\nHID_NAME=SteelSeries Arctis Nova Pro Wireless\nHID_PHYS=usb-0000:0a:00.0-2.1.1.4.4.4/input4\nHID_UNIQ=\nMODALIAS=hid:b0003g0001v00001038p000012E0\n";
        assert_eq!(matches_uevent(base), Some((0x12e0, "Arctis Nova Pro")));
        let other_iface = base.replace("/input4", "/input3");
        assert_eq!(matches_uevent(&other_iface), None);
        let mouse = "HID_ID=0005:0000046D:0000B034\nHID_PHYS=20:e1:5d:b2:0a:65\n";
        assert_eq!(matches_uevent(mouse), None);
        assert_eq!(device_id(), "hid:1038:12e0");
    }

    #[test]
    fn sidetone_and_eq_words() {
        assert_eq!(parse_sidetone("0"), Ok(0));
        assert_eq!(parse_sidetone("128"), Ok(128));
        for bad in ["129", "300", "-1", "loud", ""] {
            assert!(parse_sidetone(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_eq("0"), Ok(0));
        assert_eq!(parse_eq("bass"), Ok(1));
        assert_eq!(parse_eq("Focus"), Ok(2));
        assert_eq!(parse_eq("3"), Ok(3));
        // Slot 4 is the custom curve, not a preset.
        for bad in ["4", "voice", ""] {
            assert!(parse_eq(bad).is_err(), "{bad}");
        }
    }

    /// `headsetcontrol` 4.4.0 exits 0 whether or not the action worked.
    #[test]
    fn headsetcontrol_reports_each_action() {
        let out = r#"{"actions": [
            {"capability": "CAP_SIDETONE", "device": "x", "status": "success", "value": 64},
            {"capability": "CAP_EQUALIZER_PRESET", "device": "x", "status": "failure",
             "value": -1, "error_message": "HID write failed"}
        ], "device_count": 1}"#;
        assert_eq!(action_result(out, "CAP_SIDETONE"), Ok(()));
        assert_eq!(
            action_result(out, "CAP_EQUALIZER_PRESET"),
            Err("headsetcontrol: HID write failed".into())
        );
        assert!(action_result(r#"{"device_count": 0, "devices": []}"#, "CAP_SIDETONE").is_err());
        assert!(action_result("", "CAP_SIDETONE").is_err());
    }
}
