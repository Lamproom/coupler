//! What BlueZ and UPower say about a device, parsed from plain property
//! maps. D-Bus values become [`Value`]s in the daemon's zbus glue;
//! everything after that is testable without a bus.

use crate::model::Kind;
use std::collections::HashMap;

/// A D-Bus property value, as much of it as Coupler reads.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(String),
    Other,
}

impl Value {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::UInt(u) => Some(*u as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::UInt(u) => Some(*u),
            Value::Int(i) if *i >= 0 => Some(*i as u64),
            _ => None,
        }
    }
}

pub type Props = HashMap<String, Value>;

/// A Bluetooth device from BlueZ (`org.bluez.Device1`, with
/// `org.bluez.Battery1` when it has one).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BtDevice {
    /// Its object path, for Connect and Disconnect.
    pub path: String,
    /// Upper case, `DF:53:2C:74:9A:18`.
    pub address: String,
    pub name: String,
    pub icon: Option<String>,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub battery: Option<u8>,
}

impl BtDevice {
    /// A Device1 property map, with the Battery1 one when there is one.
    pub fn parse(path: &str, dev: &Props, battery: Option<&Props>) -> Option<BtDevice> {
        let address = dev.get("Address")?.as_str()?.to_ascii_uppercase();
        let name = dev
            .get("Alias")
            .or_else(|| dev.get("Name"))
            .and_then(Value::as_str)
            .map(clean)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| address.clone());
        let flag = |k: &str| dev.get(k).and_then(Value::as_bool).unwrap_or(false);
        Some(BtDevice {
            path: path.to_string(),
            address,
            name,
            icon: dev.get("Icon").and_then(Value::as_str).map(String::from),
            paired: flag("Paired") || flag("Bonded"),
            trusted: flag("Trusted"),
            connected: flag("Connected"),
            battery: battery.and_then(battery_percent),
        })
    }

    /// Whether a Device1 PropertiesChanged map carries any field Coupler tracks
    /// (skipping RSSI, TxPower and advertisement churn).
    pub fn affects(changed: &Props) -> bool {
        changed.keys().any(|k| {
            matches!(
                k.as_str(),
                "Alias" | "Icon" | "Paired" | "Trusted" | "Connected" | "Bonded"
            )
        })
    }

    /// Applies a PropertiesChanged on Device1.
    pub fn update(&mut self, changed: &Props) {
        if let Some(n) = changed
            .get("Alias")
            .and_then(Value::as_str)
            .map(clean)
            .filter(|n| !n.is_empty())
        {
            self.name = n;
        }
        if let Some(i) = changed.get("Icon").and_then(Value::as_str) {
            self.icon = Some(i.to_string());
        }
        for (k, field) in [
            ("Paired", &mut self.paired),
            ("Trusted", &mut self.trusted),
            ("Connected", &mut self.connected),
        ] {
            if let Some(b) = changed.get(k).and_then(Value::as_bool) {
                *field = b;
            }
        }
        if let Some(b) = changed.get("Bonded").and_then(Value::as_bool) {
            self.paired |= b;
        }
    }

    pub fn kind(&self) -> Kind {
        kind_from_icon(self.icon.as_deref().unwrap_or_default())
    }
}

/// Battery1's `Percentage`.
pub fn battery_percent(p: &Props) -> Option<u8> {
    p.get("Percentage")
        .and_then(Value::as_f64)
        .map(|v| v.clamp(0.0, 100.0).round() as u8)
}

/// BlueZ names a device's kind by a freedesktop icon name.
pub fn kind_from_icon(icon: &str) -> Kind {
    match icon {
        "input-mouse" | "input-tablet" => Kind::Mouse,
        "input-keyboard" => Kind::Keyboard,
        "input-gaming" => Kind::Controller,
        "audio-headset" | "audio-headphones" => Kind::Headset,
        _ => Kind::Other,
    }
}

/// Names come from the device: no control characters, at most 64 chars.
pub fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect::<String>()
        .trim()
        .to_string()
}

/// A battery UPower knows (`org.freedesktop.UPower.Device`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpDevice {
    pub path: String,
    /// `hidpp_battery_1`: changes on every reconnect, never an identity.
    pub native: String,
    /// For a Bluetooth device, its address in lower case.
    pub serial: String,
    pub model: String,
    pub vendor: String,
    /// UPower's device type.
    pub kind: u32,
    pub percent: Option<u8>,
    /// UPower's state: 1 charging, 2 discharging, 4 full, 5 pending charge.
    pub state: u32,
    pub present: bool,
    /// The machine's own supply (a laptop battery, a UPS), not a device.
    pub power_supply: bool,
}

/// UPower's device types that Coupler shows.
pub mod uptype {
    pub const LINE_POWER: u32 = 1;
    pub const BATTERY: u32 = 2;
    pub const UPS: u32 = 3;
    pub const MOUSE: u32 = 5;
    pub const KEYBOARD: u32 = 6;
    pub const GAMING_INPUT: u32 = 12;
    pub const HEADSET: u32 = 17;
    pub const HEADPHONES: u32 = 19;
}

impl UpDevice {
    pub fn parse(path: &str, p: &Props) -> UpDevice {
        let s = |k: &str| {
            p.get(k)
                .and_then(Value::as_str)
                .map(clean)
                .unwrap_or_default()
        };
        let mut d = UpDevice {
            path: path.to_string(),
            native: s("NativePath"),
            serial: s("Serial").to_ascii_lowercase(),
            model: s("Model"),
            vendor: s("Vendor"),
            ..Default::default()
        };
        d.update(p);
        d
    }

    /// Applies a PropertiesChanged.
    pub fn update(&mut self, p: &Props) {
        if let Some(t) = p.get("Type").and_then(Value::as_u64) {
            self.kind = t as u32;
        }
        if let Some(v) = p.get("Percentage").and_then(Value::as_f64) {
            self.percent = Some(v.clamp(0.0, 100.0).round() as u8);
        }
        if let Some(v) = p.get("State").and_then(Value::as_u64) {
            self.state = v as u32;
        }
        if let Some(b) = p.get("IsPresent").and_then(Value::as_bool) {
            self.present = b;
        }
        if let Some(b) = p.get("PowerSupply").and_then(Value::as_bool) {
            self.power_supply = b;
        }
        if let Some(m) = p.get("Model").and_then(Value::as_str) {
            self.model = clean(m);
        }
    }

    /// A peripheral with a battery, not the machine's own power.
    pub fn is_peripheral(&self) -> bool {
        !self.power_supply
            && !matches!(
                self.kind,
                uptype::LINE_POWER | uptype::BATTERY | uptype::UPS
            )
            && !self.path.ends_with("/DisplayDevice")
    }

    pub fn charging(&self) -> bool {
        matches!(self.state, 1 | 5)
    }

    pub fn device_kind(&self) -> Kind {
        match self.kind {
            uptype::MOUSE => Kind::Mouse,
            uptype::KEYBOARD => Kind::Keyboard,
            uptype::GAMING_INPUT => Kind::Controller,
            uptype::HEADSET | uptype::HEADPHONES => Kind::Headset,
            _ => Kind::Other,
        }
    }

    /// Its Bluetooth address, when the serial is one.
    pub fn bt_address(&self) -> Option<String> {
        let s = &self.serial;
        let ok = s.len() == 17
            && s.split(':').count() == 6
            && s.split(':')
                .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()));
        ok.then(|| s.to_ascii_uppercase())
    }

    /// The identity it keeps across reconnects: its serial, else its model.
    pub fn id(&self) -> String {
        let key = if !self.serial.is_empty() {
            self.serial.clone()
        } else if !self.model.is_empty() {
            self.model.to_ascii_lowercase().replace(' ', "-")
        } else {
            self.native.clone()
        };
        format!("upower:{key}")
    }

    pub fn name(&self) -> String {
        match (self.vendor.is_empty(), self.model.is_empty()) {
            (_, false) => self.model.clone(),
            (false, true) => self.vendor.clone(),
            (true, true) => self.native.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(pairs: &[(&str, Value)]) -> Props {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    /// `busctl --system introspect org.bluez /org/bluez/hci0/dev_DF_53_2C_74_9A_18`
    /// on Nate's desk, 17 Dec 2026.
    #[test]
    fn bluez_mouse() {
        let dev = props(&[
            ("Address", Value::Str("DF:53:2C:74:9A:18".into())),
            ("Name", Value::Str("MX Master 3S".into())),
            ("Alias", Value::Str("MX Master 3S".into())),
            ("Icon", Value::Str("input-mouse".into())),
            ("Paired", Value::Bool(true)),
            ("Trusted", Value::Bool(true)),
            ("Connected", Value::Bool(true)),
        ]);
        let bat = props(&[("Percentage", Value::UInt(85))]);
        let d = BtDevice::parse("/org/bluez/hci0/dev_DF_53_2C_74_9A_18", &dev, Some(&bat)).unwrap();
        assert_eq!(d.address, "DF:53:2C:74:9A:18");
        assert_eq!(d.kind(), Kind::Mouse);
        assert_eq!(d.battery, Some(85));
        assert!(d.paired && d.trusted && d.connected);

        let mut d = d;
        d.update(&props(&[("Connected", Value::Bool(false))]));
        assert!(!d.connected);
        assert_eq!(d.name, "MX Master 3S");
    }

    #[test]
    fn rssi_only_does_not_affect_device() {
        assert!(!BtDevice::affects(&Props::new()));
        assert!(!BtDevice::affects(&props(&[("RSSI", Value::Int(-62))])));
        assert!(!BtDevice::affects(&props(&[
            ("RSSI", Value::Int(-58)),
            ("TxPower", Value::Int(4)),
        ])));
        assert!(BtDevice::affects(&props(&[
            ("RSSI", Value::Int(-60)),
            ("Connected", Value::Bool(true)),
        ])));
        assert!(BtDevice::affects(&props(&[(
            "Alias",
            Value::Str("Renamed".into()),
        )])));
    }

    #[test]
    fn bluez_names_are_cleaned() {
        let dev = props(&[
            ("Address", Value::Str("7c:96:d2:1d:71:d0".into())),
            ("Alias", Value::Str("Razer\u{7} Leviathan\n".into())),
            ("Icon", Value::Str("audio-card".into())),
        ]);
        let d = BtDevice::parse("/x", &dev, None).unwrap();
        assert_eq!(d.name, "Razer Leviathan");
        assert_eq!(d.address, "7C:96:D2:1D:71:D0");
        assert_eq!(d.kind(), Kind::Other);
        assert!(BtDevice::parse("/x", &Props::new(), None).is_none());
    }

    /// `busctl --system introspect org.freedesktop.UPower
    /// /org/freedesktop/UPower/devices/battery_hidpp_battery_1`.
    #[test]
    fn upower_mouse() {
        let p = props(&[
            ("NativePath", Value::Str("hidpp_battery_1".into())),
            ("Serial", Value::Str("df:53:2c:74:9a:18".into())),
            ("Model", Value::Str("MX Master 3S".into())),
            ("Vendor", Value::Str("Logitech".into())),
            ("Type", Value::UInt(5)),
            ("Percentage", Value::Float(85.0)),
            ("State", Value::UInt(2)),
            ("IsPresent", Value::Bool(true)),
            ("PowerSupply", Value::Bool(false)),
        ]);
        let mut d = UpDevice::parse(
            "/org/freedesktop/UPower/devices/battery_hidpp_battery_1",
            &p,
        );
        assert!(d.is_peripheral());
        assert_eq!(d.device_kind(), Kind::Mouse);
        assert_eq!(d.bt_address().as_deref(), Some("DF:53:2C:74:9A:18"));
        assert_eq!(d.id(), "upower:df:53:2c:74:9a:18");
        assert_eq!(d.percent, Some(85));
        assert!(!d.charging());
        d.update(&props(&[("State", Value::UInt(1))]));
        assert!(d.charging());
    }

    #[test]
    fn upower_skips_the_machine() {
        let laptop = UpDevice::parse(
            "/org/freedesktop/UPower/devices/battery_BAT0",
            &props(&[("Type", Value::UInt(2)), ("PowerSupply", Value::Bool(true))]),
        );
        assert!(!laptop.is_peripheral());
        let display = UpDevice::parse(
            "/org/freedesktop/UPower/devices/DisplayDevice",
            &props(&[("Type", Value::UInt(5))]),
        );
        assert!(!display.is_peripheral());
        let dongle = UpDevice::parse(
            "/p",
            &props(&[
                ("Serial", Value::Str("4082-1234".into())),
                ("Model", Value::Str("K850".into())),
                ("Type", Value::UInt(6)),
            ]),
        );
        assert_eq!(dongle.bt_address(), None);
        assert_eq!(dongle.device_kind(), Kind::Keyboard);
        assert_eq!(dongle.id(), "upower:4082-1234");
    }
}
