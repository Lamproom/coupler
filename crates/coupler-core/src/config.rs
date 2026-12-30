//! `~/.config/coupler/config.toml`. Every key is optional; an empty or
//! missing file gives a working setup with no key lights. The lights and
//! their presets are the only part most people write:
//!
//! ```toml
//! [lights]
//! default = "camera"
//!
//! [[light]]
//! name = "left"
//! address = "192.168.20.90"
//! role = "key"
//!
//! [[preset]]
//! name = "camera"
//! key = 36
//! mireds = 312
//! ```

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub battery: BatteryConfig,
    pub headset: HeadsetConfig,
    pub lights: LightsConfig,
    pub light: Vec<LightConfig>,
    pub preset: Vec<Preset>,
    pub history: HistoryConfig,
    pub bar: BarConfig,
    pub drawer: DrawerConfig,
    pub theme: ThemeConfig,
    pub calls: CallsConfig,
    pub drives: DrivesConfig,
}

/// What Coupler does when a removable drive arrives while the screen is locked.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LockedPolicy {
    /// Hold the drive unmounted and notify after unlock.
    #[default]
    Hold,
    /// Refuse to auto-mount while locked without holding.
    Deny,
    /// Only auto-mount drives listed by UUID in `[[drives.device]]`.
    KnownOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DrivesConfig {
    /// Watch UDisks2 for removable drives, USB sticks, and SD cards.
    pub enabled: bool,
    /// Automatically mount newly inserted unencrypted drives when unlocked.
    pub auto_mount: bool,
    /// Policy for drives inserted while the session is locked.
    pub while_locked: LockedPolicy,
    /// Send Telegraph notifications for mount, eject, held, and busy drives.
    pub notify: bool,
    /// Command used to open a mounted directory.
    pub open_command: Vec<String>,
    /// Per-volume overrides keyed by filesystem or LUKS container UUID.
    pub device: Vec<DriveRule>,
}

impl Default for DrivesConfig {
    fn default() -> Self {
        DrivesConfig {
            enabled: true,
            auto_mount: true,
            while_locked: LockedPolicy::Hold,
            notify: true,
            open_command: vec!["xdg-open".into()],
            device: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct DriveRule {
    pub uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_mount: Option<bool>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub luks_broker_secret: Option<String>,
    #[serde(default)]
    pub open_on_mount: bool,
    #[serde(default)]
    pub ignore: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CallsConfig {
    /// Check batteries against the next call on the calendar.
    pub enabled: bool,
    /// What prints the agenda as JSON (Timetable's).
    pub command: Vec<String>,
    /// Minutes between asks.
    pub poll_minutes: u32,
    /// How far ahead a call counts.
    pub lookahead_hours: u32,
    /// The kinds of device a call needs.
    pub kinds: Vec<crate::model::Kind>,
}

impl Default for CallsConfig {
    fn default() -> Self {
        CallsConfig {
            enabled: true,
            command: ["timetable", "agenda", "--days", "2", "--json"]
                .map(String::from)
                .to_vec(),
            poll_minutes: 5,
            lookahead_hours: 4,
            kinds: vec![crate::model::Kind::Headset, crate::model::Kind::Mouse],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct BatteryConfig {
    /// At or under this percent the lamp turns amber.
    pub amber: u8,
    /// At or under this percent it turns red.
    pub red: u8,
    /// Under this many hours left (at the device's own drain) the lamp
    /// turns amber whatever the percent: it will not last the day. 0 is off.
    pub amber_hours: u16,
    /// One notification per device per discharge when it turns amber or
    /// red, through the desktop's notification server (Telegraph).
    pub notify: bool,
    /// Run once per device when its battery starts wearing (drain per day
    /// and charge time both up a fifth over months), with `{name}`,
    /// `{id}` and `{note}` filled in: to file a task, say. Empty is off.
    pub wear_command: Vec<String>,
}

impl Default for BatteryConfig {
    fn default() -> Self {
        BatteryConfig {
            amber: 25,
            red: 10,
            amber_hours: 8,
            notify: true,
            wear_command: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HeadsetConfig {
    /// Read the Arctis Nova Pro base station over hidraw.
    pub enabled: bool,
    /// Seconds between status requests when no other program asked: the
    /// longest the headset's `connected` can lag its power switch.
    pub poll_seconds: u32,
    /// The headset's own Bluetooth address, when it is paired too: that
    /// Bluetooth device folds into the headset instead of being listed
    /// twice.
    pub bluetooth: Option<String>,
}

impl Default for HeadsetConfig {
    fn default() -> Self {
        HeadsetConfig {
            enabled: true,
            poll_seconds: 2,
            bluetooth: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct LightsConfig {
    /// The preset `coupler light on` and the toggle use.
    pub default: Option<String>,
    /// Seconds between asks, to catch changes made from the Elgato app.
    /// Coupler asks again right after any change it makes.
    pub poll_seconds: u32,
    /// Colour temperatures (mireds) that looked wrong on camera: the Lights
    /// tab's sliders warn within 8 of one.
    pub bad_mireds: Vec<u16>,
    /// Triggers that turn the lights off while they hold (Layover away).
    pub off_when: Vec<String>,
    /// Put the lights back as they were when every `off_when` ends.
    pub restore: bool,
}

impl Default for LightsConfig {
    fn default() -> Self {
        LightsConfig {
            default: None,
            poll_seconds: 60,
            bad_mireds: vec![],
            off_when: vec![],
            restore: true,
        }
    }
}

/// The key to fill ratio, `3.3:1`, or `None` without a fill.
pub fn ratio(key: u8, fill: u8) -> Option<String> {
    (fill > 0).then(|| format!("{:.1}:1", key as f64 / fill as f64))
}

/// The bad temperature `mireds` is near, if any.
pub fn near_bad(cfg: &LightsConfig, mireds: u16) -> Option<u16> {
    cfg.bad_mireds
        .iter()
        .copied()
        .find(|b| b.abs_diff(mireds) <= 8)
}

/// An Elgato Key Light (or anything that speaks its local HTTP API).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LightConfig {
    pub name: String,
    /// An IP address or host name; a DHCP reservation keeps it put.
    pub address: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// `key`, `fill` or `back`: which level of a preset it takes.
    #[serde(default)]
    pub role: Option<String>,
}

fn default_port() -> u16 {
    9123
}

/// The roles a preset can set a level for.
pub const ROLES: [&str; 3] = ["key", "fill", "back"];

/// A lighting setup: a brightness per role and one colour temperature.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub name: String,
    /// Brightness 1 to 100 for the light whose role is `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back: Option<u8>,
    /// For a light with no role, or a role this preset leaves out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness: Option<u8>,
    /// Colour temperature in mireds, 143 (7000K) to 344 (2900K).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mireds: Option<u16>,
    /// Triggers that put this preset on while they hold (Logbook on air).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<String>,
}

impl Preset {
    /// The brightness this preset gives a light with `role`.
    pub fn level(&self, role: Option<&str>) -> Option<u8> {
        let by_role = match role {
            Some("key") => self.key,
            Some("fill") => self.fill,
            Some("back") => self.back,
            _ => None,
        };
        by_role.or(self.brightness)
    }

    /// `key 36 · fill 11 · 3205K`.
    pub fn summary(&self) -> String {
        let mut parts = vec![];
        for (role, v) in [("key", self.key), ("fill", self.fill), ("back", self.back)] {
            if let Some(v) = v {
                parts.push(format!("{role} {v}"));
            }
        }
        if let Some(b) = self.brightness {
            parts.push(format!("{b}%"));
        }
        if let Some(m) = self.mireds {
            parts.push(format!("{}K", kelvin(m)));
        }
        parts.join(" \u{b7} ")
    }
}

/// Mireds to kelvin, to the nearest 5.
pub fn kelvin(mireds: u16) -> u32 {
    let k = 1_000_000.0 / mireds.max(1) as f64;
    ((k / 5.0).round() * 5.0) as u32
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryConfig {
    /// Days the history keeps battery readings and connection changes.
    pub keep_days: u32,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        HistoryConfig { keep_days: 400 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct BarConfig {
    /// The layer-shell namespace of the bar surface, used to find its edge.
    pub namespace: String,
    /// Show the battery percentage beside the device glyph.
    pub show_percent: bool,
}

impl Default for BarConfig {
    fn default() -> Self {
        BarConfig {
            namespace: "waybar".into(),
            show_percent: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DrawerConfig {
    /// The panel's width, its most height as a share of the screen, and the
    /// gap it keeps from the bar.
    pub width: f64,
    pub max_height: f64,
    pub gap: f64,
    /// The terminal the Pair tab opens `bluetoothctl` in. Empty: `$TERMINAL`,
    /// else the first of kitty, foot, alacritty, ghostty, wezterm, konsole,
    /// gnome-terminal and xterm that is installed. With arguments
    /// (`kitty --class float-term -e`) the program goes after them.
    pub terminal: String,
}

impl Default for DrawerConfig {
    fn default() -> Self {
        DrawerConfig {
            width: 400.0,
            max_height: 0.8,
            gap: 8.0,
            terminal: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    /// The font family for the drawer; the suite's when unset.
    pub font: Option<String>,
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config =
            toml::from_str(text).map_err(|e| e.to_string().trim().replace('\n', " "))?;
        c.validate()?;
        Ok(c)
    }

    /// What TOML cannot say: names unique, levels in range, the default
    /// preset there.
    fn validate(&self) -> Result<(), String> {
        let mut names = std::collections::HashSet::new();
        for l in &self.light {
            if l.name.trim().is_empty() {
                return Err("a [[light]] has no name".into());
            }
            if !names.insert(l.name.as_str()) {
                return Err(format!("two lights are called {}", l.name));
            }
            if let Some(r) = &l.role
                && !ROLES.contains(&r.as_str())
            {
                return Err(format!(
                    "light {}: role {r} is not one of {}",
                    l.name,
                    ROLES.join(", ")
                ));
            }
        }
        let triggers = self
            .preset
            .iter()
            .flat_map(|p| &p.when)
            .chain(&self.lights.off_when);
        for t in triggers {
            if !crate::follow::TRIGGERS.contains(&t.as_str()) {
                return Err(format!(
                    "{t} is not a trigger (there is {})",
                    crate::follow::TRIGGERS.join(", ")
                ));
            }
        }
        let mut names = std::collections::HashSet::new();
        for p in &self.preset {
            if !names.insert(p.name.as_str()) {
                return Err(format!("two presets are called {}", p.name));
            }
            if ["on", "off", "toggle", "status"].contains(&p.name.as_str()) {
                return Err(format!(
                    "a preset cannot be called {} (it is a light command)",
                    p.name
                ));
            }
            for v in [p.key, p.fill, p.back, p.brightness].into_iter().flatten() {
                if !(1..=100).contains(&v) {
                    return Err(format!("preset {}: brightness {v} is not 1 to 100", p.name));
                }
            }
            if let Some(m) = p.mireds
                && !(143..=344).contains(&m)
            {
                return Err(format!(
                    "preset {}: mireds {m} is not 143 to 344 (7000K to 2900K)",
                    p.name
                ));
            }
        }
        if let Some(d) = &self.lights.default
            && !self.preset.iter().any(|p| &p.name == d)
        {
            return Err(format!(
                "[lights] default = {d}, but no preset has that name"
            ));
        }
        if self.battery.red > self.battery.amber || self.battery.amber > 100 {
            return Err("[battery] needs red <= amber <= 100".into());
        }
        let mut uuids = std::collections::HashSet::new();
        for d in &self.drives.device {
            let trimmed = d.uuid.trim();
            if trimmed.is_empty() {
                return Err("a [[drives.device]] has an empty uuid".into());
            }
            if !uuids.insert(trimmed.to_ascii_lowercase()) {
                return Err(format!("two [[drives.device]] rules share uuid {trimmed}"));
            }
            if let Some(secret) = &d.luks_broker_secret
                && !crate::drives::is_valid_broker_secret(secret)
            {
                return Err(format!(
                    "drive {trimmed}: luks_broker_secret {secret} must match [A-Z_][A-Z0-9_]*"
                ));
            }
        }
        Ok(())
    }

    /// The config and, when the file is broken, why (the defaults are used).
    pub fn load() -> (Config, Option<String>) {
        let path = crate::paths::config_file();
        match std::fs::read_to_string(&path) {
            Ok(text) => match Config::parse(&text) {
                Ok(c) => (c, None),
                Err(e) => (Config::default(), Some(format!("{}: {e}", path.display()))),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), None),
            Err(e) => (
                Config::default(),
                Some(format!("cannot read {}: {e}", path.display())),
            ),
        }
    }

    pub fn preset(&self, name: &str) -> Option<&Preset> {
        self.preset.iter().find(|p| p.name == name)
    }

    /// The preset to turn the lights on with: the default, else the first.
    pub fn default_preset(&self) -> Option<&Preset> {
        match &self.lights.default {
            Some(d) => self.preset(d),
            None => self.preset.first(),
        }
    }

    pub fn thresholds(&self) -> crate::model::Thresholds {
        crate::model::Thresholds {
            amber: self.battery.amber,
            red: self.battery.red,
            amber_hours: self.battery.amber_hours,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratio_and_bad_temperatures() {
        assert_eq!(ratio(36, 11).as_deref(), Some("3.3:1"));
        assert_eq!(ratio(36, 0), None);
        let c = Config::parse("[lights]\nbad_mireds = [344]").unwrap();
        assert_eq!(near_bad(&c.lights, 340), Some(344));
        assert_eq!(near_bad(&c.lights, 312), None);
    }

    #[test]
    fn empty_is_the_defaults() {
        let c = Config::parse("").unwrap();
        assert_eq!(c, Config::default());
        assert_eq!(c.lights.poll_seconds, 60);
        assert_eq!(c.headset.poll_seconds, 2);
        assert!(c.default_preset().is_none());
    }

    #[test]
    fn the_example_parses() {
        let text = include_str!("../../../packaging/examples/config.toml");
        let c = Config::parse(text).unwrap();
        let camera = c.default_preset().unwrap();
        assert_eq!(camera.name, "camera");
        assert_eq!(camera.level(Some("key")), Some(36));
        assert_eq!(camera.level(Some("fill")), Some(11));
        assert_eq!(camera.mireds, Some(312));
        assert_eq!(camera.summary(), "key 36 \u{b7} fill 11 \u{b7} 3205K");
    }

    #[test]
    fn mistakes_are_errors() {
        assert!(Config::parse("[lights]\ntimeout = 3").is_err());
        let two =
            "[[light]]\nname = \"a\"\naddress = \"x\"\n[[light]]\nname = \"a\"\naddress = \"y\"";
        assert!(Config::parse(two).unwrap_err().contains("two lights"));
        let bad_role = "[[light]]\nname = \"a\"\naddress = \"x\"\nrole = \"rim\"";
        assert!(Config::parse(bad_role).is_err());
        assert!(Config::parse("[[preset]]\nname = \"p\"\nkey = 0").is_err());
        assert!(Config::parse("[[preset]]\nname = \"p\"\nmireds = 400").is_err());
        assert!(Config::parse("[[preset]]\nname = \"off\"").is_err());
        assert!(Config::parse("[lights]\ndefault = \"nope\"").is_err());
        assert!(Config::parse("[battery]\namber = 10\nred = 20").is_err());
        assert!(
            Config::parse("[lights]\noff_when = [\"layover.gone\"]")
                .unwrap_err()
                .contains("not a trigger")
        );
        assert!(Config::parse("[[drives.device]]\nuuid = \"\"").is_err());
        assert!(
            Config::parse("[[drives.device]]\nuuid = \"abc\"\n[[drives.device]]\nuuid = \"ABC\"")
                .is_err()
        );
        assert!(
            Config::parse("[[drives.device]]\nuuid = \"abc\"\nluks_broker_secret = \"bad-name\"")
                .is_err()
        );
        assert!(
            Config::parse(
                "[drives]\nwhile_locked = \"known-only\"\n[[drives.device]]\nuuid = \"1234-5678\"\nluks_broker_secret = \"VAULT_KEY\""
            )
            .is_ok()
        );
    }

    #[test]
    fn levels_fall_back_to_brightness() {
        let p = Preset {
            name: "x".into(),
            key: Some(40),
            brightness: Some(20),
            ..Default::default()
        };
        assert_eq!(p.level(Some("key")), Some(40));
        assert_eq!(p.level(Some("fill")), Some(20));
        assert_eq!(p.level(None), Some(20));
        assert_eq!(kelvin(312), 3205);
        assert_eq!(kelvin(344), 2905);
    }
}
