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
    pub mat: MatConfig,
    pub camera: CameraConfig,
    pub camera_preset: Vec<CameraPreset>,
    pub scene: Vec<Scene>,
    pub phones: PhonesConfig,
    pub phone: Vec<PhoneConfig>,
    pub deck: DeckConfig,
}

/// Optional sibling `rig.toml` holding desk scenes, camera presets, or mat/camera settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct RigFile {
    pub mat: Option<MatConfig>,
    pub camera: Option<CameraConfig>,
    pub camera_preset: Vec<CameraPreset>,
    pub scene: Vec<Scene>,
    pub phones: Option<PhonesConfig>,
    pub phone: Vec<PhoneConfig>,
    pub deck: Option<DeckConfig>,
}

/// Steam Deck (or other Switchyard peer) host battery read from `yard peers --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct DeckConfig {
    pub enabled: bool,
    /// Switchyard peer name (for example `"deck"`). Unset disables polling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    pub name: String,
    pub command: Vec<String>,
    pub poll_seconds: u32,
}

impl Default for DeckConfig {
    fn default() -> Self {
        DeckConfig {
            enabled: true,
            peer: None,
            name: "Steam Deck".into(),
            command: vec!["yard".into(), "peers".into(), "--json".into()],
            poll_seconds: 60,
        }
    }
}

/// Android phone reachability, `adb` guard, and `scrcpy` launcher settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PhonesConfig {
    pub enabled: bool,
    pub poll_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adb: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrcpy: Option<String>,
    pub scrcpy_args: Vec<String>,
    /// Start the preferred `adb` server when port 5037 is idle. Unset (`None`)
    /// starts it when `[[phone]]` is non-empty and stays passive otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_server: Option<bool>,
}

impl Default for PhonesConfig {
    fn default() -> Self {
        PhonesConfig {
            enabled: true,
            poll_seconds: 15,
            adb: None,
            scrcpy: None,
            scrcpy_args: vec!["--stay-awake".into()],
            start_server: None,
        }
    }
}

/// One known Android phone tracked even when unplugged or off Wi-Fi.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct PhoneConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub wireless: bool,
}

impl RigFile {
    pub fn parse(text: &str) -> Result<RigFile, String> {
        toml::from_str(text).map_err(|e| e.to_string().trim().replace('\n', " "))
    }
}

/// Corsair MM700 RGB doorway mousepad configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct MatConfig {
    pub enabled: bool,
    /// 0 to 100.
    pub brightness: u8,
    /// React automatically to Logbook, Layover, and Signal Box triggers.
    pub follow: bool,
    /// Triggers that turn the mat off while they hold (Layover away / dark).
    pub off_when: Vec<String>,
    pub idle_color: String,
    pub on_air_color: String,
    pub attention_color: String,
    /// Per-zone brightness trim (0 to 100), multiplied with `brightness`.
    pub left_brightness: u8,
    pub right_brightness: u8,
    pub logo_brightness: u8,
}

impl MatConfig {
    pub fn zone_brightness(&self) -> crate::mm700::ZoneBrightness {
        crate::mm700::ZoneBrightness {
            left: self.left_brightness.min(100),
            right: self.right_brightness.min(100),
            logo: self.logo_brightness.min(100),
        }
    }
}

impl Default for MatConfig {
    fn default() -> Self {
        MatConfig {
            enabled: true,
            brightness: 65,
            follow: true,
            off_when: vec!["layover.away".into()],
            idle_color: "#327ca8".into(),
            on_air_color: "#c9323e".into(),
            attention_color: "#d9962b".into(),
            left_brightness: 100,
            right_brightness: 100,
            logo_brightness: 100,
        }
    }
}

/// Elgato Cam Link 4K (or generic V4L2 camera) configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct CameraConfig {
    pub enabled: bool,
    /// Explicit `/dev/videoN` path; auto-detected when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_preset: Option<String>,
}

impl Default for CameraConfig {
    fn default() -> Self {
        CameraConfig {
            enabled: true,
            device: None,
            default_preset: None,
        }
    }
}

/// Named V4L2 camera control preset.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct CameraPreset {
    pub name: String,
    #[serde(default)]
    pub controls: std::collections::BTreeMap<String, i32>,
}

impl CameraPreset {
    pub fn info(&self) -> crate::camera::CameraPresetInfo {
        crate::camera::CameraPresetInfo {
            name: self.name.clone(),
            summary: crate::camera::summarize_controls(&self.controls),
            controls: self.controls.clone(),
        }
    }
}

/// Declarative desk scene coordinating Coupler hardware and Points audio/interface settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Light preset name or `"off"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lights: Option<String>,
    /// `"auto"`, `"off"`, or a color name / `#RRGGBB`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headset_sidetone: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headset_eq: Option<u8>,
    /// Camera preset name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<String>,
    /// Points output device selector (id or name substring).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Points input device selector (id or name substring).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yeti_mute: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scarlett_phantom: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scarlett_direct_monitor: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scarlett_air: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents_mute: Option<bool>,
}

impl Scene {
    pub fn summary(&self) -> String {
        let mut parts = vec![];
        if let Some(l) = &self.lights {
            parts.push(format!("lights {l}"));
        }
        if let Some(m) = &self.mat {
            parts.push(format!("mat {m}"));
        }
        if let Some(c) = &self.camera {
            parts.push(format!("cam {c}"));
        }
        if let Some(s) = self.headset_sidetone {
            parts.push(format!("sidetone {s}"));
        }
        if let Some(eq) = self.headset_eq {
            let word = crate::headset::EQ_PRESETS
                .get(eq as usize)
                .map(|(w, _)| *w)
                .unwrap_or("custom");
            parts.push(format!("eq {word}"));
        }
        if let Some(o) = &self.output {
            parts.push(format!("out {o}"));
        }
        if let Some(i) = &self.input {
            parts.push(format!("in {i}"));
        }
        if let Some(m) = self.yeti_mute {
            parts.push(if m { "yeti mute" } else { "yeti live" }.into());
        }
        if let Some(p) = self.scarlett_phantom {
            parts.push(if p { "48V on" } else { "48V off" }.into());
        }
        if let Some(dm) = self.scarlett_direct_monitor {
            parts.push(if dm { "monitor on" } else { "monitor off" }.into());
        }
        if let Some(air) = &self.scarlett_air {
            parts.push(format!("air {air}"));
        }
        if let Some(am) = self.agents_mute {
            parts.push(if am { "agents muted" } else { "agents unmuted" }.into());
        }
        parts.join(" \u{b7} ")
    }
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
        if self.mat.brightness > 100 {
            return Err("[mat] brightness must be 0 to 100".into());
        }
        for (label, v) in [
            ("left_brightness", self.mat.left_brightness),
            ("right_brightness", self.mat.right_brightness),
            ("logo_brightness", self.mat.logo_brightness),
        ] {
            if v > 100 {
                return Err(format!("[mat] {label} must be 0 to 100"));
            }
        }
        for (label, c) in [
            ("idle_color", &self.mat.idle_color),
            ("on_air_color", &self.mat.on_air_color),
            ("attention_color", &self.mat.attention_color),
        ] {
            crate::mm700::parse_color(c).map_err(|e| format!("[mat] {label}: {e}"))?;
        }
        for t in &self.mat.off_when {
            if !crate::follow::TRIGGERS.contains(&t.as_str()) {
                return Err(format!(
                    "[mat] off_when: {t} is not a trigger (there is {})",
                    crate::follow::TRIGGERS.join(", ")
                ));
            }
        }
        let mut cam_names = std::collections::HashSet::new();
        for cp in &self.camera_preset {
            let name = cp.name.trim();
            if name.is_empty() {
                return Err("a [[camera_preset]] has no name".into());
            }
            if ["reset", "set"].contains(&name) {
                return Err(format!(
                    "a camera preset cannot be called {name} (it is a camera command)"
                ));
            }
            if !cam_names.insert(cp.name.as_str()) {
                return Err(format!("two camera presets are called {}", cp.name));
            }
        }
        if let Some(def) = &self.camera.default_preset
            && !self.camera_preset.iter().any(|p| &p.name == def)
        {
            return Err(format!(
                "[camera] default_preset = {def}, but no [[camera_preset]] has that name"
            ));
        }
        let mut scene_names = std::collections::HashSet::new();
        for s in &self.scene {
            let name = s.name.trim();
            if name.is_empty() {
                return Err("a [[scene]] has no name".into());
            }
            if ["ls", "list"].contains(&name) {
                return Err(format!(
                    "a scene cannot be called {name} (it is a scene command)"
                ));
            }
            if !scene_names.insert(s.name.as_str()) {
                return Err(format!("two scenes are called {}", s.name));
            }
            if let Some(l) = &s.lights
                && l != "off"
                && !self.preset.iter().any(|p| &p.name == l)
            {
                return Err(format!(
                    "scene {}: lights = {l}, but no [[preset]] has that name",
                    s.name
                ));
            }
            if let Some(m) = &s.mat
                && !m.eq_ignore_ascii_case("auto")
            {
                crate::mm700::parse_color(m).map_err(|e| format!("scene {}: {e}", s.name))?;
            }
            if let Some(st) = s.headset_sidetone
                && st > crate::headset::SIDETONE_MAX
            {
                return Err(format!(
                    "scene {}: headset_sidetone {st} is not 0 to {}",
                    s.name,
                    crate::headset::SIDETONE_MAX
                ));
            }
            if let Some(eq) = s.headset_eq
                && (eq as usize) >= crate::headset::EQ_PRESETS.len()
            {
                return Err(format!(
                    "scene {}: headset_eq {eq} is not 0 to {}",
                    s.name,
                    crate::headset::EQ_PRESETS.len() - 1
                ));
            }
            if let Some(cp) = &s.camera
                && !self.camera_preset.iter().any(|p| &p.name == cp)
            {
                return Err(format!(
                    "scene {}: camera = {cp}, but no [[camera_preset]] has that name",
                    s.name
                ));
            }
            if let Some(air) = &s.scarlett_air {
                let norm = air.trim().to_ascii_lowercase().replace([' ', '+'], "");
                if !matches!(
                    norm.as_str(),
                    "off" | "presence" | "presencedrive" | "drive"
                ) {
                    return Err(format!(
                        "scene {}: scarlett_air `{air}` must be off, presence, or presence+drive",
                        s.name
                    ));
                }
            }
        }
        if self.phones.poll_seconds == 0 {
            return Err("[phones] poll_seconds must be at least 1".into());
        }
        let mut phone_names = std::collections::HashSet::new();
        let mut phone_serials = std::collections::HashSet::new();
        for p in &self.phone {
            let name = p.name.trim();
            if name.is_empty() {
                return Err("a [[phone]] has no name".into());
            }
            if !phone_names.insert(name.to_ascii_lowercase()) {
                return Err(format!("two phones are called {name}"));
            }
            let serial = p.serial.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let addr = p
                .address
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if serial.is_none() && addr.is_none() {
                return Err(format!("phone {name} needs a serial or address"));
            }
            if let Some(s) = serial
                && !phone_serials.insert(s.to_ascii_lowercase())
            {
                return Err(format!("two phones share serial {s}"));
            }
        }
        if self.deck.poll_seconds == 0 {
            return Err("[deck] poll_seconds must be at least 1".into());
        }
        if self
            .deck
            .peer
            .as_deref()
            .is_some_and(|p| p.trim().is_empty())
        {
            return Err("[deck] peer cannot be empty".into());
        }
        if self.deck.enabled && self.deck.peer.is_some() && self.deck.command.is_empty() {
            return Err("[deck] command cannot be empty".into());
        }
        Ok(())
    }

    /// Merges an optional sibling `rig.toml` overlay into this config before validating.
    pub fn merge_rig_str(&mut self, rig_text: &str) -> Result<(), String> {
        let rig = RigFile::parse(rig_text)?;
        if let Some(mat) = rig.mat {
            self.mat = mat;
        }
        if let Some(camera) = rig.camera {
            self.camera = camera;
        }
        for cp in rig.camera_preset {
            if let Some(existing) = self.camera_preset.iter_mut().find(|p| p.name == cp.name) {
                *existing = cp;
            } else {
                self.camera_preset.push(cp);
            }
        }
        for s in rig.scene {
            if let Some(existing) = self.scene.iter_mut().find(|x| x.name == s.name) {
                *existing = s;
            } else {
                self.scene.push(s);
            }
        }
        if let Some(phones) = rig.phones {
            self.phones = phones;
        }
        for p in rig.phone {
            if let Some(existing) = self
                .phone
                .iter_mut()
                .find(|x| x.name.eq_ignore_ascii_case(&p.name))
            {
                *existing = p;
            } else {
                self.phone.push(p);
            }
        }
        if let Some(deck) = rig.deck {
            self.deck = deck;
        }
        self.validate()
    }

    /// The config and, when the file (or optional sibling `rig.toml`) is broken,
    /// why (the defaults are used).
    pub fn load() -> (Config, Option<String>) {
        let path = crate::paths::config_file();
        let mut cfg = match std::fs::read_to_string(&path) {
            Ok(text) => match Config::parse(&text) {
                Ok(c) => c,
                Err(e) => return (Config::default(), Some(format!("{}: {e}", path.display()))),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => {
                return (
                    Config::default(),
                    Some(format!("cannot read {}: {e}", path.display())),
                );
            }
        };
        let rig_path = crate::paths::rig_file();
        match std::fs::read_to_string(&rig_path) {
            Ok(text) => {
                if let Err(e) = cfg.merge_rig_str(&text) {
                    return (
                        Config::default(),
                        Some(format!("{}: {e}", rig_path.display())),
                    );
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return (
                    Config::default(),
                    Some(format!("cannot read {}: {e}", rig_path.display())),
                );
            }
        }
        (cfg, None)
    }

    pub fn camera_preset(&self, name: &str) -> Option<&CameraPreset> {
        self.camera_preset.iter().find(|p| p.name == name)
    }

    pub fn scene(&self, name: &str) -> Option<&Scene> {
        self.scene.iter().find(|s| s.name == name)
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

    #[test]
    fn mat_camera_scene_and_rig_overlay() {
        let mut c = Config::parse(
            "[[preset]]\nname = \"camera\"\nkey = 36\n\
             [mat]\nbrightness = 70\nright_brightness = 45\n\
             [[camera_preset]]\nname = \"call\"\ncontrols = { brightness = -2, contrast = 132 }\n\
             [[scene]]\nname = \"call\"\nlights = \"camera\"\nmat = \"crimson\"\ncamera = \"call\"\nscarlett_air = \"presence\"\n",
        )
        .unwrap();
        assert_eq!(c.mat.brightness, 70);
        assert_eq!(
            c.mat.zone_brightness(),
            crate::mm700::ZoneBrightness {
                left: 100,
                right: 45,
                logo: 100,
            }
        );
        assert_eq!(c.scene("call").unwrap().camera.as_deref(), Some("call"));
        c.merge_rig_str(
            "[[scene]]\nname = \"focus\"\nlights = \"off\"\nmat = \"frost\"\nagents_mute = true\n",
        )
        .unwrap();
        assert_eq!(c.scene.len(), 2);
        assert_eq!(c.scene("focus").unwrap().agents_mute, Some(true));
        // Bad scene references fail validation.
        assert!(
            Config::parse("[[scene]]\nname = \"bad\"\nlights = \"missing\"")
                .unwrap_err()
                .contains("no [[preset]]")
        );
        assert!(
            Config::parse("[[scene]]\nname = \"bad\"\nscarlett_air = \"turbo\"")
                .unwrap_err()
                .contains("scarlett_air")
        );
        assert!(
            Config::parse("[mat]\nbrightness = 120")
                .unwrap_err()
                .contains("0 to 100")
        );
    }

    #[test]
    fn phones_config_and_rig_merge() {
        let mut c = Config::parse(
            "[phones]\npoll_seconds = 10\n\
             [[phone]]\nname = \"Pixel\"\nserial = \"62250DLCQ000SE\"\nwireless = true\n",
        )
        .unwrap();
        assert_eq!(c.phones.poll_seconds, 10);
        assert_eq!(c.phone.len(), 1);
        c.merge_rig_str(
            "[[phone]]\nname = \"pixel\"\nserial = \"62250DLCQ000SE\"\naddress = \"192.168.1.237\"\nwireless = true\n\
             [[phone]]\nname = \"Moto G\"\nserial = \"ZT422DG9VN\"\n",
        )
        .unwrap();
        assert_eq!(c.phone.len(), 2);
        assert_eq!(c.phone[0].address.as_deref(), Some("192.168.1.237"));
        assert!(Config::parse("[phones]\npoll_seconds = 0").is_err());
        assert!(Config::parse("[[phone]]\nname = \"\"").is_err());
        assert!(Config::parse("[[phone]]\nname = \"Orphan\"").is_err());
        assert!(
            Config::parse(
                "[[phone]]\nname = \"A\"\nserial = \"S1\"\n[[phone]]\nname = \"a\"\nserial = \"S2\""
            )
            .is_err()
        );
        assert!(
            Config::parse(
                "[[phone]]\nname = \"A\"\nserial = \"S1\"\n[[phone]]\nname = \"B\"\nserial = \"s1\""
            )
            .is_err()
        );
    }

    #[test]
    fn deck_config_and_rig_merge() {
        let mut c = Config::parse("").unwrap();
        assert!(c.deck.enabled);
        assert!(c.deck.peer.is_none());
        assert_eq!(c.deck.name, "Steam Deck");
        assert_eq!(c.deck.command, vec!["yard", "peers", "--json"]);
        assert_eq!(c.deck.poll_seconds, 60);

        let parsed =
            Config::parse("[deck]\npeer = \"deck\"\nname = \"Deck OLED\"\npoll_seconds = 30\n")
                .unwrap();
        assert_eq!(parsed.deck.peer.as_deref(), Some("deck"));
        assert_eq!(parsed.deck.name, "Deck OLED");
        assert_eq!(parsed.deck.poll_seconds, 30);

        c.merge_rig_str("[deck]\npeer = \"deck\"\ncommand = [\"custom-yard\", \"peers\"]\n")
            .unwrap();
        assert_eq!(c.deck.peer.as_deref(), Some("deck"));
        assert_eq!(c.deck.command, vec!["custom-yard", "peers"]);

        assert!(Config::parse("[deck]\npoll_seconds = 0").is_err());
        assert!(Config::parse("[deck]\npeer = \"  \"").is_err());
        assert!(Config::parse("[deck]\npeer = \"deck\"\ncommand = []").is_err());
    }
}
