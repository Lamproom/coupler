//! What BlueZ and UPower say about a device, parsed from plain property
//! maps. D-Bus values become [`Value`]s in the daemon's zbus glue;
//! everything after that is testable without a bus.

use crate::model::{Kind, LinkTransport};
use std::collections::HashMap;

/// A D-Bus property value, as much of it as Coupler reads.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(String),
    StrList(Vec<String>),
    U16Keys(Vec<u16>),
    Bytes(Vec<u8>),
    BytesList(Vec<Vec<u8>>),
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

    pub fn as_i16(&self) -> Option<i16> {
        match self {
            Value::Int(i) => i16::try_from(*i).ok(),
            Value::UInt(u) => i16::try_from(*u).ok(),
            _ => None,
        }
    }

    pub fn as_str_list(&self) -> Option<&[String]> {
        match self {
            Value::StrList(list) => Some(list.as_slice()),
            _ => None,
        }
    }

    pub fn as_u16_keys(&self) -> Option<&[u16]> {
        match self {
            Value::U16Keys(keys) => Some(keys.as_slice()),
            _ => None,
        }
    }

    pub fn as_cstr_lossy(&self) -> Option<String> {
        match self {
            Value::Bytes(bytes) => Some(cstr_lossy(bytes)),
            Value::Str(s) => Some(s.trim_end_matches('\0').to_string()),
            _ => None,
        }
    }

    pub fn as_cstr_list(&self) -> Option<Vec<String>> {
        match self {
            Value::BytesList(items) => Some(
                items
                    .iter()
                    .map(|b| cstr_lossy(b))
                    .filter(|s| !s.is_empty())
                    .collect(),
            ),
            Value::StrList(items) => Some(
                items
                    .iter()
                    .map(|s| s.trim_end_matches('\0').to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
            ),
            _ => None,
        }
    }
}

fn cstr_lossy(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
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
    pub rssi: Option<i16>,
    pub class: Option<u32>,
    pub appearance: Option<u16>,
    pub uuids: Vec<String>,
    pub vendor_id: Option<u16>,
    pub address_type: Option<String>,
}

fn best_name(dev: &Props, address: &str) -> String {
    let pick = |k: &str| {
        dev.get(k)
            .and_then(Value::as_str)
            .map(clean)
            .filter(|n| !n.is_empty())
    };
    let alias = pick("Alias");
    let raw_name = pick("Name");
    if let Some(a) = alias
        && !looks_like_address(&a, address)
    {
        return a;
    }
    if let Some(n) = raw_name {
        return n;
    }
    address.to_string()
}

fn looks_like_address(name: &str, address: &str) -> bool {
    name.replace('-', ":").eq_ignore_ascii_case(address)
}

impl BtDevice {
    /// A Device1 property map, with the Battery1 one when there is one.
    pub fn parse(path: &str, dev: &Props, battery: Option<&Props>) -> Option<BtDevice> {
        let address = dev.get("Address")?.as_str()?.to_ascii_uppercase();
        let name = best_name(dev, &address);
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
            rssi: dev.get("RSSI").and_then(Value::as_i16),
            class: dev
                .get("Class")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            appearance: dev
                .get("Appearance")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok()),
            uuids: dev
                .get("UUIDs")
                .and_then(Value::as_str_list)
                .map(|l| l.iter().map(|u| u.to_ascii_lowercase()).collect())
                .unwrap_or_default(),
            vendor_id: dev
                .get("ManufacturerData")
                .and_then(Value::as_u16_keys)
                .and_then(|k| k.first().copied()),
            address_type: dev
                .get("AddressType")
                .and_then(Value::as_str)
                .map(String::from),
        })
    }

    /// Whether a Device1 PropertiesChanged signal carries any field Coupler
    /// tracks. RSSI and ManufacturerData updates are accepted only while
    /// discovering so idle beacon churn never wakes the yard; RSSI
    /// invalidation is always accepted so stale values clear after a scan.
    pub fn affects(changed: &Props, invalidated: &[String], discovering: bool) -> bool {
        changed.keys().any(|k| {
            matches!(
                k.as_str(),
                "Alias"
                    | "Name"
                    | "Icon"
                    | "Paired"
                    | "Trusted"
                    | "Connected"
                    | "Bonded"
                    | "Class"
                    | "Appearance"
                    | "UUIDs"
                    | "AddressType"
            ) || (discovering && matches!(k.as_str(), "RSSI" | "ManufacturerData"))
        }) || invalidated.iter().any(|k| k == "RSSI")
    }

    /// Whether a change is nothing but how strongly the device is heard.
    pub fn only_signal(changed: &Props) -> bool {
        changed
            .keys()
            .all(|k| matches!(k.as_str(), "RSSI" | "ManufacturerData" | "ServiceData"))
    }

    /// Applies a PropertiesChanged on Device1.
    pub fn update(&mut self, changed: &Props) {
        if changed.contains_key("Alias") || changed.contains_key("Name") {
            let alias = changed
                .get("Alias")
                .and_then(Value::as_str)
                .map(clean)
                .filter(|n| !n.is_empty());
            let raw_name = changed
                .get("Name")
                .and_then(Value::as_str)
                .map(clean)
                .filter(|n| !n.is_empty());
            if let Some(a) = alias {
                if !looks_like_address(&a, &self.address) {
                    self.name = a;
                } else if let Some(n) = raw_name {
                    self.name = n;
                } else if self.is_unnamed() {
                    self.name = a;
                }
            } else if let Some(n) = raw_name {
                self.name = n;
            }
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
        if let Some(r) = changed.get("RSSI").and_then(Value::as_i16) {
            self.rssi = Some(r);
        }
        if let Some(c) = changed
            .get("Class")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
        {
            self.class = Some(c);
        }
        if let Some(a) = changed
            .get("Appearance")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
        {
            self.appearance = Some(a);
        }
        if let Some(list) = changed.get("UUIDs").and_then(Value::as_str_list) {
            self.uuids = list.iter().map(|u| u.to_ascii_lowercase()).collect();
        }
        if let Some(keys) = changed.get("ManufacturerData").and_then(Value::as_u16_keys)
            && let Some(first) = keys.first().copied()
        {
            self.vendor_id = Some(first);
        }
        if let Some(at) = changed.get("AddressType").and_then(Value::as_str) {
            self.address_type = Some(at.to_string());
        }
    }

    /// Clears tracked properties invalidated by BlueZ.
    pub fn invalidate(&mut self, invalidated: &[String]) {
        if invalidated.iter().any(|k| k == "RSSI") {
            self.rssi = None;
        }
    }

    /// True when BlueZ has no friendly name for this device (empty or MAC-only).
    pub fn is_unnamed(&self) -> bool {
        self.name.trim().is_empty() || looks_like_address(&self.name, &self.address)
    }

    /// Best-effort device kind from Icon, BLE Appearance, BR/EDR Class, then UUIDs.
    pub fn kind(&self) -> Kind {
        let from_icon = kind_from_icon(self.icon.as_deref().unwrap_or_default());
        if from_icon != Kind::Other {
            return from_icon;
        }
        if let Some(a) = self.appearance {
            let k = kind_from_appearance(a);
            if k != Kind::Other {
                return k;
            }
        }
        if let Some(c) = self.class {
            let k = kind_from_class(c);
            if k != Kind::Other {
                return k;
            }
        }
        kind_from_uuids(&self.uuids)
    }

    /// Best guess at radio transport when no live HCI link is present.
    pub fn inferred_transport(&self) -> Option<LinkTransport> {
        if self.class.is_some() {
            return Some(LinkTransport::Classic);
        }
        if self.appearance.is_some() || self.address_type.as_deref() == Some("random") {
            return Some(LinkTransport::Le);
        }
        if self
            .uuids
            .iter()
            .any(|u| u.starts_with("0000110b-") || u.starts_with("0000111e-"))
        {
            return Some(LinkTransport::Classic);
        }
        if self.uuids.iter().any(|u| u.starts_with("00001812-")) {
            return Some(LinkTransport::Le);
        }
        None
    }

    /// Short human-readable capability tags from advertised BlueZ UUIDs.
    pub fn capabilities(&self) -> Vec<String> {
        let mut out = Vec::new();
        let has = |prefix: &str| self.uuids.iter().any(|u| u.starts_with(prefix));
        if has("0000110b-") || has("0000110a-") {
            out.push("A2DP".into());
        }
        if has("0000110e-") || has("0000110c-") {
            out.push("AVRCP".into());
        }
        if has("0000111e-") || has("0000111f-") {
            out.push("HFP".into());
        }
        if has("00001124-") || has("00001812-") {
            out.push("HID".into());
        }
        if has("0000180f-") {
            out.push("Battery".into());
        }
        out
    }

    /// Manufacturer name when the company ID is recognized.
    pub fn vendor(&self) -> Option<&'static str> {
        self.vendor_id.and_then(vendor_name)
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

/// BLE GAP Appearance category fallback (Assigned Numbers).
pub fn kind_from_appearance(appearance: u16) -> Kind {
    match appearance {
        961 => Kind::Keyboard,
        962 | 965 => Kind::Mouse,
        963 | 964 => Kind::Controller,
        2112..=2118 | 2176..=2182 => Kind::Headset,
        _ => Kind::Other,
    }
}

/// BR/EDR Class of Device fallback.
pub fn kind_from_class(class: u32) -> Kind {
    let major = (class >> 8) & 0x1f;
    let minor = (class >> 2) & 0x3f;
    match major {
        // Audio/Video
        4 => match minor {
            1 | 2 | 6 => Kind::Headset,
            _ => Kind::Other,
        },
        // Peripheral
        5 => match (minor >> 4) & 0x03 {
            1 => Kind::Keyboard,
            2 => Kind::Mouse,
            _ => match minor & 0x0f {
                1 | 2 => Kind::Controller,
                _ => Kind::Other,
            },
        },
        _ => Kind::Other,
    }
}

fn kind_from_uuids(uuids: &[String]) -> Kind {
    let has = |prefix: &str| uuids.iter().any(|u| u.starts_with(prefix));
    if has("0000110b-") || has("0000111e-") {
        Kind::Headset
    } else {
        Kind::Other
    }
}

/// Common Bluetooth SIG company identifiers for unnamed BLE hints.
pub fn vendor_name(id: u16) -> Option<&'static str> {
    match id {
        0x0006 => Some("Microsoft"),
        0x004C => Some("Apple"),
        0x0059 => Some("Nordic"),
        0x005D => Some("Realtek"),
        0x0075 => Some("Samsung"),
        0x009E => Some("Bose"),
        0x00E0 => Some("Google"),
        0x0111 => Some("SteelSeries"),
        0x012D => Some("Sony"),
        0x01DA => Some("Logitech"),
        0x055D => Some("Valve"),
        0x067C => Some("Tile"),
        _ => None,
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
    fn rssi_only_affects_while_discovering() {
        assert!(!BtDevice::affects(&Props::new(), &[], false));
        assert!(!BtDevice::affects(
            &props(&[("RSSI", Value::Int(-62))]),
            &[],
            false
        ));
        assert!(BtDevice::affects(
            &props(&[("RSSI", Value::Int(-62))]),
            &[],
            true
        ));
        assert!(BtDevice::affects(
            &props(&[("ManufacturerData", Value::U16Keys(vec![0x004C]))]),
            &[],
            true
        ));
        assert!(!BtDevice::affects(
            &props(&[("RSSI", Value::Int(-58)), ("TxPower", Value::Int(4)),]),
            &[],
            false
        ));
        assert!(BtDevice::affects(
            &props(&[("RSSI", Value::Int(-60)), ("Connected", Value::Bool(true)),]),
            &[],
            false
        ));
        assert!(BtDevice::affects(
            &props(&[("Alias", Value::Str("Renamed".into()))]),
            &[],
            false
        ));
        let inv = vec!["RSSI".to_string()];
        assert!(BtDevice::affects(&Props::new(), &inv, false));
        let mut d = BtDevice {
            rssi: Some(-61),
            ..Default::default()
        };
        d.invalidate(&inv);
        assert_eq!(d.rssi, None);
    }

    #[test]
    fn kind_fallback_class_appearance_and_uuids() {
        // BLE Appearance mouse.
        let d = BtDevice::parse(
            "/x",
            &props(&[
                ("Address", Value::Str("AA:BB:CC:DD:EE:01".into())),
                ("Appearance", Value::UInt(962)),
            ]),
            None,
        )
        .unwrap();
        assert_eq!(d.kind(), Kind::Mouse);
        assert!(d.is_unnamed());

        // BR/EDR Class gamepad (major 5, minor 0x02 = joystick/gamepad).
        let pad = BtDevice::parse(
            "/x",
            &props(&[
                ("Address", Value::Str("AA:BB:CC:DD:EE:02".into())),
                ("Name", Value::Str("Pad".into())),
                ("Class", Value::UInt(0x000508)),
            ]),
            None,
        )
        .unwrap();
        assert_eq!(pad.kind(), Kind::Controller);
        assert!(!pad.is_unnamed());

        // UUID fallback for A2DP sink.
        let spk = BtDevice::parse(
            "/x",
            &props(&[
                ("Address", Value::Str("AA:BB:CC:DD:EE:03".into())),
                ("Alias", Value::Str("AA-BB-CC-DD-EE-03".into())),
                ("Name", Value::Str("Studio Buds".into())),
                (
                    "UUIDs",
                    Value::StrList(vec!["0000110b-0000-1000-8000-00805f9b34fb".into()]),
                ),
            ]),
            None,
        )
        .unwrap();
        assert_eq!(spk.name, "Studio Buds");
        assert_eq!(spk.kind(), Kind::Headset);
        assert_eq!(spk.capabilities(), vec!["A2DP"]);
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
