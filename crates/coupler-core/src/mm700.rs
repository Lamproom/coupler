//! Corsair MM700 RGB mousepad lighting over hidraw (Corsair V2 protocol).
//!
//! The MM700 (`1b1c:1b9b`) and MM700 3XL (`1b1c:1bc9`) expose a vendor control
//! interface on `input1` (usage page `0xFF42`). Reports are 65 bytes on Linux
//! hidraw (leading `0x00` report id followed by the 64-byte wired command
//! packet starting with `0x08`).
//!
//! The mousepad has three RGB zones: left edge (0), right edge (1), and logo
//! (2), written together in planar order `[r0, r1, r2, g0, g1, g2, b0, b1, b2]`.
//! In software render mode the device reverts to its hardware rainbow after
//! about 60 seconds without a write, so the daemon sends a keepalive every 30
//! seconds.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Corsair USB vendor id.
pub const VENDOR: u16 = 0x1b1c;
/// Known MM700 product ids and labels.
pub const PRODUCTS: &[(u16, &str)] = &[
    (0x1b9b, "Corsair MM700 RGB"),
    (0x1bc9, "Corsair MM700 RGB 3XL"),
];
/// The HID interface that accepts Corsair V2 lighting packets.
pub const INTERFACE: &str = "input1";

/// Linux hidraw packet length (1-byte report id `0x00` + 64-byte payload).
pub const PACKET_SIZE: usize = 65;
/// Wired command header byte at offset 1.
pub const CMD_WRITE: u8 = 0x08;
/// Opcodes at offset 2.
pub const OP_SET: u8 = 0x01;
pub const OP_GET: u8 = 0x02;
pub const OP_STOP_TX: u8 = 0x05;
pub const OP_BLK_W1: u8 = 0x06;
pub const OP_START_TX: u8 = 0x0d;
pub const OP_KEEPALIVE: u8 = 0x12;

pub const REG_RENDER_MODE: u8 = 0x03;
pub const RENDER_MODE_HW: u8 = 0x01;
pub const RENDER_MODE_SW: u8 = 0x02;

pub const REG_LIGHT_CTRL: u8 = 0x5f;
pub const LIGHT_CTRL_PRIMARY: u8 = 0x22;
pub const LIGHT_CTRL_FALLBACK: u8 = 0x01;

/// Calm frost blue (open / focus).
pub const DEFAULT_IDLE: Rgb = Rgb::new(0x32, 0x7c, 0xa8);
/// Soft crimson (On Air / live call or mic).
pub const DEFAULT_ON_AIR: Rgb = Rgb::new(0xc9, 0x32, 0x3e);
/// Warm amber (recording / screen share / YubiKey touch waiting).
pub const DEFAULT_ATTENTION: Rgb = Rgb::new(0xd9, 0x96, 0x2b);
/// Off.
pub const OFF: Rgb = Rgb::new(0, 0, 0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    pub fn is_off(self) -> bool {
        self.r == 0 && self.g == 0 && self.b == 0
    }

    pub fn scaled(self, brightness: u8) -> Self {
        let p = brightness.min(100) as u16;
        Self {
            r: ((self.r as u16 * p + 50) / 100) as u8,
            g: ((self.g as u16 * p + 50) / 100) as u8,
            b: ((self.b as u16 * p + 50) / 100) as u8,
        }
    }
}

/// The three MM700 RGB zones: left edge, right edge, and corner logo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ZoneColors {
    pub left: Rgb,
    pub right: Rgb,
    pub logo: Rgb,
}

impl ZoneColors {
    pub const fn solid(c: Rgb) -> Self {
        Self {
            left: c,
            right: c,
            logo: c,
        }
    }

    pub const fn off() -> Self {
        Self::solid(OFF)
    }

    pub fn scaled(self, brightness: u8) -> Self {
        Self {
            left: self.left.scaled(brightness),
            right: self.right.scaled(brightness),
            logo: self.logo.scaled(brightness),
        }
    }

    pub fn scaled_zones(self, brightness: u8, trim: ZoneBrightness) -> Self {
        let scale = |c: Rgb, zone: u8| {
            let m = brightness.min(100) as u32;
            let z = zone.min(100) as u32;
            Rgb {
                r: ((c.r as u32 * m * z + 5000) / 10_000) as u8,
                g: ((c.g as u32 * m * z + 5000) / 10_000) as u8,
                b: ((c.b as u32 * m * z + 5000) / 10_000) as u8,
            }
        };
        Self {
            left: scale(self.left, trim.left),
            right: scale(self.right, trim.right),
            logo: scale(self.logo, trim.logo),
        }
    }

    /// Planar RGB byte order expected by Corsair V2 `BLK_W1`: R0 R1 R2 G0 G1 G2 B0 B1 B2.
    pub const fn planar_rgb(self) -> [u8; 9] {
        [
            self.left.r,
            self.right.r,
            self.logo.r,
            self.left.g,
            self.right.g,
            self.logo.g,
            self.left.b,
            self.right.b,
            self.logo.b,
        ]
    }
}

/// Start a lighting transaction (`tx_id` = 0 during init probe, 1 for frame writes).
pub fn pkt_start_tx(tx_id: u8, light_ctrl: u8) -> [u8; PACKET_SIZE] {
    let mut b = [0u8; PACKET_SIZE];
    b[1] = CMD_WRITE;
    b[2] = OP_START_TX;
    b[3] = tx_id;
    b[4] = light_ctrl;
    b
}

/// End a lighting transaction (`opt` = 0).
pub fn pkt_stop_tx(opt: u8) -> [u8; PACKET_SIZE] {
    let mut b = [0u8; PACKET_SIZE];
    b[1] = CMD_WRITE;
    b[2] = OP_STOP_TX;
    b[3] = 0x01;
    b[4] = opt;
    b
}

/// Switch between hardware (`0x01`) and software (`0x02`) render mode.
pub fn pkt_set_render_mode(mode: u8) -> [u8; PACKET_SIZE] {
    let mut b = [0u8; PACKET_SIZE];
    b[1] = CMD_WRITE;
    b[2] = OP_SET;
    b[3] = REG_RENDER_MODE;
    b[5] = mode;
    b
}

/// Query the lighting control register (`0x5F`) as part of the Corsair V2 init handshake.
pub fn pkt_get_light_ctrl() -> [u8; PACKET_SIZE] {
    let mut b = [0u8; PACKET_SIZE];
    b[1] = CMD_WRITE;
    b[2] = OP_GET;
    b[3] = REG_LIGHT_CTRL;
    b[5] = 0x00;
    b
}

/// Single-block frame write to persistent handle 0 containing all three MM700 zones in planar RGB order.
pub fn pkt_frame(zones: ZoneColors) -> [u8; PACKET_SIZE] {
    let mut b = [0u8; PACKET_SIZE];
    b[1] = CMD_WRITE;
    b[2] = OP_BLK_W1;
    b[3] = 0x00;
    b[4] = 9;
    b[5] = 0x00;
    b[8..17].copy_from_slice(&zones.planar_rgb());
    b
}

/// Keepalive packet (`0x12`) sent every 20 seconds to keep the MM700 in software mode.
pub fn pkt_keepalive() -> [u8; PACKET_SIZE] {
    let mut b = [0u8; PACKET_SIZE];
    b[1] = CMD_WRITE;
    b[2] = OP_KEEPALIVE;
    b
}

/// Parses a color name (`crimson`, `frost`, `amber`, `off`, etc.) or `#RRGGBB`.
pub fn parse_color(s: &str) -> Result<Rgb, String> {
    let t = s.trim();
    match t.to_ascii_lowercase().as_str() {
        "off" | "black" => return Ok(OFF),
        "crimson" | "on-air" | "onair" | "red" => return Ok(DEFAULT_ON_AIR),
        "frost" | "open" | "focus" | "blue" => return Ok(DEFAULT_IDLE),
        "amber" | "attention" | "recording" | "yellow" => return Ok(DEFAULT_ATTENTION),
        "green" => return Ok(Rgb::new(0x4f, 0xa8, 0x72)),
        "white" => return Ok(Rgb::new(0xd8, 0xde, 0xe9)),
        _ => {}
    }
    let hex = t.strip_prefix('#').unwrap_or(t);
    if hex.len() != 6 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "bad mat color `{s}` (use off, crimson, frost, amber, or #RRGGBB)"
        ));
    }
    let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| format!("bad mat color `{s}`"))?;
    let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| format!("bad mat color `{s}`"))?;
    let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| format!("bad mat color `{s}`"))?;
    Ok(Rgb::new(r, g, b))
}

/// Returns `(product_id, name)` when a hidraw node's `device/uevent` belongs to an MM700 RGB `input1`.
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
    let mut parts = id?.split(':');
    let (_bus, vendor, product) = (parts.next()?, parts.next()?, parts.next()?);
    let vendor = u32::from_str_radix(vendor, 16).ok()?;
    let product = u32::from_str_radix(product, 16).ok()?;
    if vendor != VENDOR as u32 || !phys?.ends_with(&format!("/{INTERFACE}")) {
        return None;
    }
    PRODUCTS.iter().find(|(p, _)| *p as u32 == product).copied()
}

/// Current effective lighting state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum MatMode {
    #[default]
    Auto,
    Off,
    Solid,
}

/// Manual or scene override layered beneath live safety triggers (`away`, `on-air`, `asking`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum MatOverride {
    #[default]
    Auto,
    Off,
    Solid(Rgb),
}

/// Individual MM700 RGB zone selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MatZone {
    Left,
    Right,
    Logo,
}

impl MatZone {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" | "l" | "0" => Ok(Self::Left),
            "right" | "r" | "1" => Ok(Self::Right),
            "logo" | "2" => Ok(Self::Logo),
            _ => Err(format!("unknown mat zone `{s}` (use left, right, or logo)")),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Logo => "logo",
        }
    }
}

/// Per-zone brightness trim (0 to 100 each), multiplied with master `brightness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneBrightness {
    pub left: u8,
    pub right: u8,
    pub logo: u8,
}

impl Default for ZoneBrightness {
    fn default() -> Self {
        Self {
            left: 100,
            right: 100,
            logo: 100,
        }
    }
}

impl ZoneBrightness {
    pub fn is_flat(self) -> bool {
        self.left == 100 && self.right == 100 && self.logo == 100
    }

    pub fn set(&mut self, zone: MatZone, pct: u8) {
        let v = pct.min(100);
        match zone {
            MatZone::Left => self.left = v,
            MatZone::Right => self.right = v,
            MatZone::Logo => self.logo = v,
        }
    }
}

/// Command sent to the MM700 lighting controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatAction {
    Auto,
    Off,
    Color(Rgb),
    Brightness(u8),
    ZoneBrightness { zone: MatZone, brightness: u8 },
    Balance(ZoneBrightness),
}

/// Snapshot view of the MM700 RGB mousepad.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatState {
    pub present: bool,
    pub name: String,
    pub mode: MatMode,
    pub reason: String,
    pub zones: ZoneColors,
    pub brightness: u8,
    #[serde(default)]
    pub zone_brightness: ZoneBrightness,
    pub override_mode: MatOverride,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_error: Option<String>,
}

impl Default for MatState {
    fn default() -> Self {
        Self {
            present: false,
            name: "Corsair MM700 RGB".into(),
            mode: MatMode::Auto,
            reason: "idle".into(),
            zones: ZoneColors::solid(DEFAULT_IDLE),
            brightness: 65,
            zone_brightness: ZoneBrightness::default(),
            override_mode: MatOverride::Auto,
            permission_error: None,
        }
    }
}

/// Resolves the doorway mat colors from config, active triggers, and manual/scene override.
///
/// Priority when `cfg.follow` is true:
/// 1. `cfg.off_when` (Layover screensaver / dark) -> off (`"away"`)
/// 2. Live call/mic (`logbook.mic`, `logbook.meeting`): crimson, with amber logo when `broker.asking` is also active
/// 3. Recording / screen share / dictation / YubiKey ask -> amber
/// 4. Generic `logbook.on-air` -> crimson
/// 5. Manual/scene override (`MatOverride::Off` or `MatOverride::Solid`)
/// 6. Calm frost blue (`"open"`)
pub fn resolve(
    cfg: &crate::config::MatConfig,
    triggers: &BTreeSet<String>,
    ovr: MatOverride,
) -> (MatMode, ZoneColors, String) {
    let idle = parse_color(&cfg.idle_color).unwrap_or(DEFAULT_IDLE);
    let on_air = parse_color(&cfg.on_air_color).unwrap_or(DEFAULT_ON_AIR);
    let attention = parse_color(&cfg.attention_color).unwrap_or(DEFAULT_ATTENTION);

    if cfg.follow {
        if cfg.off_when.iter().any(|t| triggers.contains(t)) {
            return (MatMode::Off, ZoneColors::off(), "away".into());
        }
        let asking = triggers.contains("broker.asking");
        let live_call = triggers.contains("logbook.mic") || triggers.contains("logbook.meeting");
        if live_call {
            if asking {
                return (
                    MatMode::Solid,
                    ZoneColors {
                        left: on_air,
                        right: on_air,
                        logo: attention,
                    },
                    "on air + yubikey touch".into(),
                );
            }
            return (MatMode::Solid, ZoneColors::solid(on_air), "on air".into());
        }
        if asking {
            return (
                MatMode::Solid,
                ZoneColors::solid(attention),
                "yubikey touch".into(),
            );
        }
        if triggers.contains("logbook.recording") {
            return (
                MatMode::Solid,
                ZoneColors::solid(attention),
                "recording".into(),
            );
        }
        if triggers.contains("logbook.screen") {
            return (
                MatMode::Solid,
                ZoneColors::solid(attention),
                "screen share".into(),
            );
        }
        if triggers.contains("logbook.dictating") {
            return (
                MatMode::Solid,
                ZoneColors::solid(attention),
                "dictating".into(),
            );
        }
        if triggers.contains("logbook.on-air") {
            return (MatMode::Solid, ZoneColors::solid(on_air), "on air".into());
        }
    }

    match ovr {
        MatOverride::Off => (MatMode::Off, ZoneColors::off(), "manual off".into()),
        MatOverride::Solid(c) if c.is_off() => (MatMode::Off, ZoneColors::off(), "manual".into()),
        MatOverride::Solid(c) => (MatMode::Solid, ZoneColors::solid(c), "override".into()),
        MatOverride::Auto => (MatMode::Auto, ZoneColors::solid(idle), "open".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn packet_layouts_and_planar_order() {
        let s = pkt_start_tx(0, LIGHT_CTRL_PRIMARY);
        assert_eq!(s.len(), PACKET_SIZE);
        assert_eq!(&s[..5], &[0x00, 0x08, 0x0d, 0x00, 0x22]);

        let sw = pkt_set_render_mode(RENDER_MODE_SW);
        assert_eq!(&sw[..6], &[0x00, 0x08, 0x01, 0x03, 0x00, 0x02]);

        let g = pkt_get_light_ctrl();
        assert_eq!(&g[..6], &[0x00, 0x08, 0x02, 0x5f, 0x00, 0x00]);

        let zones = ZoneColors {
            left: Rgb::new(1, 2, 3),
            right: Rgb::new(4, 5, 6),
            logo: Rgb::new(7, 8, 9),
        };
        let f = pkt_frame(zones);
        assert_eq!(&f[..8], &[0x00, 0x08, 0x06, 0x00, 9, 0, 0, 0]);
        assert_eq!(&f[8..17], &[1, 4, 7, 2, 5, 8, 3, 6, 9]);
        assert!(f[17..].iter().all(|&b| b == 0));

        let ka = pkt_keepalive();
        assert_eq!(&ka[..4], &[0x00, 0x08, 0x12, 0x00]);
        assert!(ka[4..].iter().all(|&b| b == 0));

        let stop = pkt_stop_tx(0);
        assert_eq!(&stop[..5], &[0x00, 0x08, 0x05, 0x01, 0x00]);
    }

    #[test]
    fn matches_mm700_input1_only() {
        let u1 = "HID_ID=0003:00001B1C:00001B9B\nHID_PHYS=usb-0000:0a:00.0-2.1/input1\n";
        assert_eq!(matches_uevent(u1), Some((0x1b9b, "Corsair MM700 RGB")));
        let u3 = u1.replace("1B9B", "1BC9");
        assert_eq!(matches_uevent(&u3), Some((0x1bc9, "Corsair MM700 RGB 3XL")));
        let wrong_if = u1.replace("/input1", "/input0");
        assert_eq!(matches_uevent(&wrong_if), None);
        let wrong_vid = u1.replace("1B1C", "1038");
        assert_eq!(matches_uevent(&wrong_vid), None);
    }

    #[test]
    fn resolves_doorway_priority() {
        let cfg = crate::config::MatConfig::default();
        assert_eq!(
            resolve(&cfg, &set(&[]), MatOverride::Auto),
            (
                MatMode::Auto,
                ZoneColors::solid(DEFAULT_IDLE),
                "open".into()
            )
        );
        assert_eq!(
            resolve(&cfg, &set(&["logbook.recording"]), MatOverride::Auto),
            (
                MatMode::Solid,
                ZoneColors::solid(DEFAULT_ATTENTION),
                "recording".into()
            )
        );
        assert_eq!(
            resolve(
                &cfg,
                &set(&["logbook.mic", "logbook.on-air"]),
                MatOverride::Auto
            ),
            (
                MatMode::Solid,
                ZoneColors::solid(DEFAULT_ON_AIR),
                "on air".into()
            )
        );
        assert_eq!(
            resolve(
                &cfg,
                &set(&["logbook.mic", "logbook.on-air", "broker.asking"]),
                MatOverride::Auto
            ),
            (
                MatMode::Solid,
                ZoneColors {
                    left: DEFAULT_ON_AIR,
                    right: DEFAULT_ON_AIR,
                    logo: DEFAULT_ATTENTION,
                },
                "on air + yubikey touch".into()
            )
        );
        assert_eq!(
            resolve(
                &cfg,
                &set(&["layover.away", "logbook.mic", "broker.asking"]),
                MatOverride::Solid(DEFAULT_ON_AIR)
            ),
            (MatMode::Off, ZoneColors::off(), "away".into())
        );
        // Idle manual override applies cleanly.
        let custom = Rgb::new(0x10, 0x20, 0x30);
        assert_eq!(
            resolve(&cfg, &set(&[]), MatOverride::Solid(custom)),
            (MatMode::Solid, ZoneColors::solid(custom), "override".into())
        );
    }

    #[test]
    fn colors_and_scaling() {
        assert_eq!(parse_color("crimson"), Ok(DEFAULT_ON_AIR));
        assert_eq!(parse_color("frost"), Ok(DEFAULT_IDLE));
        assert_eq!(parse_color("amber"), Ok(DEFAULT_ATTENTION));
        assert_eq!(parse_color("off"), Ok(OFF));
        assert_eq!(parse_color("#112233"), Ok(Rgb::new(0x11, 0x22, 0x33)));
        assert!(parse_color("purple-ish").is_err());
        assert_eq!(Rgb::new(200, 100, 50).scaled(50), Rgb::new(100, 50, 25));
        assert_eq!(Rgb::new(200, 100, 50).scaled(0), OFF);

        assert_eq!(MatZone::parse("left"), Ok(MatZone::Left));
        assert_eq!(MatZone::parse("R"), Ok(MatZone::Right));
        assert_eq!(MatZone::parse("2"), Ok(MatZone::Logo));
        assert!(MatZone::parse("top").is_err());

        let base = ZoneColors::solid(Rgb::new(200, 100, 50));
        let mut zb = ZoneBrightness::default();
        assert!(zb.is_flat());
        assert_eq!(base.scaled_zones(50, zb), base.scaled(50));
        zb.set(MatZone::Right, 50);
        assert!(!zb.is_flat());
        let trimmed = base.scaled_zones(100, zb);
        assert_eq!(trimmed.left, Rgb::new(200, 100, 50));
        assert_eq!(trimmed.right, Rgb::new(100, 50, 25));
        assert_eq!(trimmed.logo, Rgb::new(200, 100, 50));
    }
}
