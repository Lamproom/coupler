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

/// The base station's name, when a hidraw node's `device/uevent` is its
/// status interface.
pub fn matches_uevent(uevent: &str) -> Option<&'static str> {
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
    PRODUCTS
        .iter()
        .find(|(p, _)| *p as u32 == product)
        .map(|(_, name)| *name)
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
        assert_eq!(matches_uevent(base), Some("Arctis Nova Pro"));
        let other_iface = base.replace("/input4", "/input3");
        assert_eq!(matches_uevent(&other_iface), None);
        let mouse = "HID_ID=0005:0000046D:0000B034\nHID_PHYS=20:e1:5d:b2:0a:65\n";
        assert_eq!(matches_uevent(mouse), None);
        assert_eq!(device_id(), "hid:1038:12e0");
    }
}
