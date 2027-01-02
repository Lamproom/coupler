//! What Coupler knows about the devices on the desk: one [`Device`] per
//! thing that runs on a battery, connects over Bluetooth or casts light,
//! whichever source it came from, and the [`Snapshot`] the bar, the drawer
//! and the CLI read.

use serde::{Deserialize, Serialize};

/// What kind of device it is. The names are part of the public JSON
/// (`coupler devices --json`), so they never change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Mouse,
    Headset,
    Keyboard,
    Controller,
    Deck,
    Lights,
    #[default]
    Other,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::Mouse,
        Kind::Headset,
        Kind::Keyboard,
        Kind::Controller,
        Kind::Deck,
        Kind::Lights,
        Kind::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Mouse => "mouse",
            Kind::Headset => "headset",
            Kind::Keyboard => "keyboard",
            Kind::Controller => "controller",
            Kind::Deck => "deck",
            Kind::Lights => "lights",
            Kind::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// A Nerd Font glyph for the bar and the drawer.
    pub fn glyph(self) -> &'static str {
        match self {
            Kind::Mouse => "\u{f037d}",
            Kind::Headset => "\u{f02ce}",
            Kind::Keyboard => "\u{f030c}",
            Kind::Controller => "\u{f0eb5}",
            Kind::Deck => "\u{f04d3}",
            Kind::Lights => "\u{f0335}",
            Kind::Other => "\u{f00af}",
        }
    }
}

/// How Coupler reaches a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Via {
    /// BlueZ, with its battery from UPower when UPower knows it.
    Bluetooth,
    /// The headset's USB base station, read over hidraw.
    BaseStation,
    /// UPower alone: a receiver dongle, a USB controller.
    Upower,
    /// A key light on the network.
    Network,
    /// A Switchyard peer reporting its host battery (for example a Steam Deck).
    Switchyard,
    #[default]
    Unknown,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Bluetooth => "bluetooth",
            Via::BaseStation => "base-station",
            Via::Upower => "upower",
            Via::Network => "network",
            Via::Switchyard => "switchyard",
            Via::Unknown => "unknown",
        }
    }
}

/// Transport of a live Bluetooth HCI link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LinkTransport {
    Classic,
    Le,
    #[default]
    Unknown,
}

impl LinkTransport {
    pub fn label(self) -> &'static str {
        match self {
            LinkTransport::Classic => "Classic",
            LinkTransport::Le => "LE",
            LinkTransport::Unknown => "Unknown",
        }
    }
}

/// Role of this host on a live Bluetooth HCI link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkRole {
    Central,
    Peripheral,
}

impl LinkRole {
    pub fn label(self) -> &'static str {
        match self {
            LinkRole::Central => "CENTRAL",
            LinkRole::Peripheral => "PERIPHERAL",
        }
    }
}

/// Health of the Bluetooth adapter hardware and BlueZ controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AdapterState {
    #[default]
    Healthy,
    Off,
    Missing,
    FirmwareStuck,
    OnboardConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AdapterHealth {
    pub state: AdapterState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hci: Option<String>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onboard_disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autosuspend_off: Option<bool>,
    #[serde(default)]
    pub can_reset_ub500: bool,
    /// `bt-force-central.service` is installed.
    #[serde(default)]
    pub can_force_central: bool,
}

/// One key light as it last answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LightState {
    pub on: bool,
    /// 0 to 100.
    pub brightness: u8,
    /// Colour temperature in mireds (143 to 344 on a Key Light).
    pub mireds: u16,
}

/// A device as the drawer and the CLI see it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Device {
    /// Stable across reconnects: `bt:<address>`, `hid:<vendor>:<product>`,
    /// `upower:<serial or path>`, `yard:<peer>` or `light:<name>`.
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub connected: bool,
    pub battery_percent: Option<u8>,
    /// `None` when the device does not say.
    pub charging: Option<bool>,
    pub via: Via,
    /// Its Bluetooth address, for connect and disconnect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// A light's state, for `kind: lights`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<LightState>,
    /// A light's role in the presets (`key`, `fill`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// When its connection last changed, in Unix milliseconds.
    #[serde(default)]
    pub since: u64,
    /// Hours until the battery is empty at this device's own drain
    /// (`coupler_core::forecast`): connected, not charging and with enough
    /// history only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours_left: Option<f64>,
    /// The same counting only time connected: how long it lasts in use. A
    /// headset off all night has days left and only hours on a call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours_in_use: Option<f64>,
    /// How much faster it drains than months ago, in percent, when its
    /// battery is wearing (`forecast::wear`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wear_percent: Option<u16>,
    /// The headset's Bluetooth side, when `[headset] bluetooth` names it:
    /// connected or not. `connected` stays the base station's link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bt_connected: Option<bool>,
    /// BlueZ `Trusted` flag for Bluetooth devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted: Option<bool>,
    /// Active HCI transport when connected (`classic` or `le`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<LinkTransport>,
    /// Active HCI link role for this PC (`central` or `peripheral`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_role: Option<LinkRole>,
    /// Last reported RSSI (dBm) from BlueZ, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i16>,
    /// Short capability labels derived from BlueZ `UUIDs` (e.g. `A2DP`, `HID`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// The sidetone and EQ preset Coupler last set, for a headset it
    /// can set them on (`headsetcontrol` is installed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tuning: Option<crate::headset::Tuning>,
}

impl Device {
    /// Its level for the lamp.
    pub fn level(&self, t: &Thresholds) -> Level {
        if !self.connected {
            return Level::Quiet;
        }
        let Some(p) = self.battery_percent else {
            return Level::Quiet;
        };
        if self.charging == Some(true) {
            return Level::Frost;
        }
        if p <= t.red {
            Level::Red
        } else if p <= t.amber || self.short(t) {
            Level::Amber
        } else {
            Level::Quiet
        }
    }

    /// Hours of use left, else hours left: what a call or the day needs.
    pub fn hours_to_empty(&self) -> Option<f64> {
        self.hours_in_use.or(self.hours_left)
    }

    /// `2 days left`, and how much of that is use when that is what runs
    /// out: `2 days left (4 hours of use)`.
    pub fn left_words(&self) -> Option<String> {
        let left = self.hours_left?;
        let words = crate::forecast::words;
        Some(match self.hours_in_use {
            Some(h) if h < left * 0.8 => format!("{} left ({} of use)", words(left), words(h)),
            _ => format!("{} left", words(left)),
        })
    }

    /// It will not last the day: fewer than `amber_hours` of use left.
    pub fn short(&self, t: &Thresholds) -> bool {
        t.amber_hours > 0
            && self.connected
            && self.charging != Some(true)
            && self
                .hours_to_empty()
                .is_some_and(|h| h < t.amber_hours as f64)
    }

    /// When it reaches the red level, in Unix milliseconds: the date to
    /// charge it by.
    pub fn charge_by(&self, t: &Thresholds, now: u64) -> Option<u64> {
        let (h, p) = (self.hours_left?, self.battery_percent?);
        if p == 0 {
            return Some(now);
        }
        let to_red = h * p.saturating_sub(t.red) as f64 / p as f64;
        Some(now + (to_red * 3_600_000.0) as u64)
    }

    /// The fields the public JSON carries (`coupler devices --json` and
    /// `coupler watch --json`): the contract other programs read.
    pub fn public(&self) -> Public {
        Public {
            id: self.id.clone(),
            kind: self.kind,
            name: self.name.clone(),
            connected: self.connected,
            battery_percent: self.battery_percent,
            charging: self.charging,
            hours_left: self.hours_left.map(|h| (h * 10.0).round() / 10.0),
            removed: false,
        }
    }
}

/// The public shape of a device. Other programs depend on it: add fields,
/// never rename or remove one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Public {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub connected: bool,
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    /// Hours until empty at its own drain, or `null` (added in 0.4).
    pub hours_left: Option<f64>,
    /// True on the last `coupler watch` line of a device that left the list
    /// (forgotten). Absent otherwise (added in 0.7).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// What `coupler status --json` prints: a contract like [`Public`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublicStatus {
    pub level: Level,
    /// The device the lamp shows.
    pub lamp: Option<Public>,
    /// How many devices need a charge.
    pub low: usize,
    /// How many devices are connected, lights aside.
    pub connected: usize,
    /// `null` when BlueZ is not running.
    pub bluetooth: Option<bool>,
    pub lights: PublicLights,
    pub drives: Vec<crate::drives::PublicVolume>,
    pub flushing_drives: usize,
    /// The drives lamp's color (added in 0.7).
    pub drives_level: Level,
    /// Tracked Android phones (added in 0.10). Omitted when empty to keep
    /// existing consumers' output compact.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phones: Vec<crate::phones::Phone>,
}

/// The key lights in [`PublicStatus`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublicLights {
    pub configured: usize,
    pub reachable: usize,
    pub on: bool,
    pub preset: Option<String>,
}

/// Battery percentages at or under which the lamp turns amber and red, and
/// the hours left under which it turns amber anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thresholds {
    pub amber: u8,
    pub red: u8,
    #[serde(default)]
    pub amber_hours: u16,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            amber: 25,
            red: 10,
            amber_hours: 8,
        }
    }
}

/// The lamp's color, least to most urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Quiet,
    /// Charging.
    Frost,
    /// Low: charge it soon.
    Amber,
    /// Nearly empty.
    Red,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Quiet => "quiet",
            Level::Frost => "frost",
            Level::Amber => "amber",
            Level::Red => "red",
        }
    }
}

/// A preset as the drawer offers it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PresetInfo {
    pub name: String,
    /// What it sets, for a tooltip: `key 36 · fill 11 · 3200K`.
    pub summary: String,
}

/// The key lights together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Lights {
    /// How many lights the config names.
    pub configured: usize,
    /// How many answered last time they were asked.
    pub reachable: usize,
    /// Any light is on.
    pub on: bool,
    /// The preset every reachable light matches, if one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub presets: Vec<PresetInfo>,
    /// The preset `coupler light on` and the toggle use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_preset: Option<String>,
    /// The preset Coupler last set (or found the lights on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<String>,
    /// Lit lights that no longer match `applied`: changed outside Coupler.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drift: Vec<Drift>,
}

/// A light changed outside Coupler, and what it is now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Drift {
    /// Its config name (`left`).
    pub light: String,
    /// What to show (`Left light`).
    pub name: String,
    pub state: LightState,
}

/// Summary of a configured desk scene for the drawer and Studio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SceneInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub summary: String,
}

/// Outcome of one step inside the most recent scene activation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SceneStepResult {
    pub step: String,
    pub ok: bool,
    pub detail: String,
}

/// Everything the bar, the drawer and the CLI read from the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Snapshot {
    /// Batteries and Bluetooth first, sorted by kind then name; the lights
    /// last.
    pub devices: Vec<Device>,
    pub lights: Lights,
    pub level: Level,
    /// The device the lamp shows: the lowest battery that is connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lamp: Option<String>,
    pub thresholds: Thresholds,
    /// Bluetooth is there and powered. `None` when BlueZ is not running.
    #[serde(default)]
    pub bluetooth: Option<bool>,
    /// Hardware/controller status (UB500 firmware, onboard conflict, hciN).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<AdapterHealth>,
    /// Devices that will not last the next call on the calendar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<crate::calls::CallWarning>,
    /// The Pair tab: discovery, the devices nearby, a pairing under way.
    #[serde(default)]
    pub pairing: Pairing,
    /// Removable drives, USB sticks, SD cards, and LUKS volumes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<crate::drives::Volume>,
    /// True when Coupler's fail-closed lock guard considers the session locked.
    #[serde(default)]
    pub session_locked: bool,
    /// Active LUKS unlock prompt for the drawer overlay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlock_prompt: Option<crate::drives::UnlockPrompt>,
    /// Corsair MM700 RGB doorway mousepad state.
    #[serde(default)]
    pub mat: crate::mm700::MatState,
    /// Elgato Cam Link 4K / V4L2 camera state and presets.
    #[serde(default)]
    pub camera: crate::camera::CameraState,
    /// Configured declarative desk scenes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenes: Vec<SceneInfo>,
    /// Name of the last activated scene.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_scene: Option<String>,
    /// Per-step outcomes from the last scene run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_results: Vec<SceneStepResult>,
    /// Active follow triggers (`logbook.*`, `layover.*`, `broker.asking`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_triggers: Vec<String>,
    /// Android phone reachability, adb server status, and active leases.
    #[serde(default)]
    pub phones: crate::phones::PhonesState,
}

/// Progress stage of an in-flight pairing operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PairStage {
    RemovingOld,
    Connecting,
    AwaitingConfirm,
    AwaitingPin,
    DisplayingCode,
    Trusting,
    PostConnect,
}

impl PairStage {
    pub fn label(self) -> &'static str {
        match self {
            PairStage::RemovingOld => "removing old bond",
            PairStage::Connecting => "pairing",
            PairStage::AwaitingConfirm => "confirm passkey",
            PairStage::AwaitingPin => "enter PIN",
            PairStage::DisplayingCode => "type code on device",
            PairStage::Trusting => "trusting",
            PairStage::PostConnect => "connecting",
        }
    }
}

/// Pairing new Bluetooth devices from the drawer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Pairing {
    /// Discovery is on (while the Pair tab is open).
    pub discovering: bool,
    /// When the active discovery will auto-stop (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discover_until_ms: Option<u64>,
    /// Unpaired devices BlueZ sees, named ones only, ranked by kind and RSSI.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nearby: Vec<Nearby>,
    /// Unpaired nameless BLE/Bluetooth devices (collapsed by default).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unnamed: Vec<Nearby>,
    /// The address being paired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<String>,
    /// Stage of the active pairing attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<PairStage>,
    /// A passkey to confirm: turns the lamp amber.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<Confirm>,
    /// A code to type on the device (`DisplayPasskey`, `DisplayPinCode`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<Confirm>,
    /// A PIN or numeric passkey requested by BlueZ (`RequestPinCode`, `RequestPasskey`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<PinPrompt>,
    /// The most recent pairing failure, cleared when another pair or scan starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<PairError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Nearby {
    pub address: String,
    pub name: String,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i16>,
    #[serde(default)]
    pub unnamed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<LinkTransport>,
}

/// A device asking for a passkey to be confirmed or typed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Confirm {
    pub address: String,
    pub name: String,
    /// Six digits, zero padded (or a PIN code).
    pub passkey: String,
    /// Number of digits typed so far (`DisplayPasskey` `entered` counter).
    #[serde(default)]
    pub entered: u16,
    /// When the prompt times out (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// A device asking the user to enter a PIN string or 6-digit numeric passkey.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PinPrompt {
    pub address: String,
    pub name: String,
    pub numeric_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// Last pairing failure shown with retry and fallback actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PairError {
    pub address: String,
    pub name: String,
    pub reason: String,
    pub raw: String,
    pub at: u64,
}

impl Snapshot {
    pub fn device(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == id)
    }

    /// The devices that need a charge: amber or red.
    pub fn low(&self) -> usize {
        self.devices
            .iter()
            .filter(|d| d.level(&self.thresholds) >= Level::Amber)
            .count()
    }

    /// What `coupler status --json` prints.
    pub fn public_status(&self) -> PublicStatus {
        PublicStatus {
            level: self.level,
            lamp: self
                .lamp
                .as_deref()
                .and_then(|id| self.device(id))
                .map(Device::public),
            low: self.low(),
            connected: self
                .devices
                .iter()
                .filter(|d| d.connected && d.kind != Kind::Lights)
                .count(),
            bluetooth: self.bluetooth,
            lights: PublicLights {
                configured: self.lights.configured,
                reachable: self.lights.reachable,
                on: self.lights.on,
                preset: self.lights.preset.clone(),
            },
            drives: self.volumes.iter().map(|v| v.public()).collect(),
            flushing_drives: self.flushing_drives(),
            drives_level: self.drives_state().level(),
            phones: self.phones.phones.clone(),
        }
    }

    /// What the drives need, the most urgent first.
    pub fn drives_state(&self) -> DrivesState {
        use crate::drives::VolumeState;
        let any = |f: fn(&VolumeState) -> bool| self.volumes.iter().any(|v| f(&v.state));
        if self.volumes.is_empty() {
            DrivesState::Empty
        } else if any(|s| *s == VolumeState::EjectBlocked) {
            DrivesState::Blocked
        } else if any(|s| *s == VolumeState::Flushing) {
            DrivesState::Flushing
        } else if any(|s| *s == VolumeState::Error) {
            DrivesState::Error
        } else if any(|s| matches!(s, VolumeState::Locked | VolumeState::HeldWhileLocked)) {
            DrivesState::Locked
        } else if self.volumes.iter().any(|v| v.is_mounted()) {
            DrivesState::Mounted
        } else {
            DrivesState::Quiet
        }
    }

    /// Number of removable drives currently flushing dirty pages for eject.
    pub fn flushing_drives(&self) -> usize {
        self.volumes.iter().filter(|v| v.is_flushing()).count()
    }

    /// Number of removable drives whose eject is blocked by open handles.
    pub fn blocked_drives(&self) -> usize {
        self.volumes.iter().filter(|v| v.is_blocked()).count()
    }
}

/// The removable drives together: one state for the bar's lamp, the
/// drawer's chip and `coupler status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrivesState {
    /// No drive is plugged in.
    Empty,
    Quiet,
    Mounted,
    /// Encrypted or held, waiting for you.
    Locked,
    Error,
    /// Writing out what is left before an eject.
    Flushing,
    /// Something holds a drive open, so it cannot be ejected.
    Blocked,
}

impl DrivesState {
    pub fn as_str(self) -> &'static str {
        match self {
            DrivesState::Empty => "empty",
            DrivesState::Quiet => "quiet",
            DrivesState::Mounted => "mounted",
            DrivesState::Locked => "locked",
            DrivesState::Error => "error",
            DrivesState::Flushing => "flushing",
            DrivesState::Blocked => "blocked",
        }
    }

    pub fn level(self) -> Level {
        match self {
            DrivesState::Empty | DrivesState::Quiet => Level::Quiet,
            DrivesState::Mounted => Level::Frost,
            DrivesState::Locked | DrivesState::Flushing => Level::Amber,
            DrivesState::Error | DrivesState::Blocked => Level::Red,
        }
    }

    /// The drawer header's words when a drive is what needs attention.
    pub fn words(self) -> &'static str {
        match self {
            DrivesState::Empty => "no drives",
            DrivesState::Quiet => "drives idle",
            DrivesState::Mounted => "drive mounted",
            DrivesState::Locked => "drive locked",
            DrivesState::Error => "drive error",
            DrivesState::Flushing => "writing to drive",
            DrivesState::Blocked => "eject blocked",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(p: u8, charging: Option<bool>) -> Device {
        Device {
            id: "bt:aa".into(),
            kind: Kind::Mouse,
            name: "Mouse".into(),
            connected: true,
            battery_percent: Some(p),
            charging,
            ..Default::default()
        }
    }

    #[test]
    fn levels() {
        let t = Thresholds::default();
        assert_eq!(mouse(85, Some(false)).level(&t), Level::Quiet);
        assert_eq!(mouse(25, None).level(&t), Level::Amber);
        assert_eq!(mouse(10, Some(false)).level(&t), Level::Red);
        assert_eq!(mouse(5, Some(true)).level(&t), Level::Frost);
        let mut off = mouse(3, None);
        off.connected = false;
        assert_eq!(off.level(&t), Level::Quiet);
    }

    #[test]
    fn short_on_time_turns_amber() {
        let t = Thresholds::default();
        let mut m = mouse(60, Some(false));
        m.hours_left = Some(30.0);
        assert_eq!(m.level(&t), Level::Quiet);
        m.hours_left = Some(5.0);
        assert_eq!(m.level(&t), Level::Amber);
        m.charging = Some(true);
        assert_eq!(m.level(&t), Level::Frost);
        let off = Thresholds {
            amber_hours: 0,
            ..t
        };
        m.charging = Some(false);
        assert_eq!(m.level(&off), Level::Quiet);
        // 60% with 50 hours left reaches 10% after 50 * 50 / 60 hours.
        m.hours_left = Some(50.0);
        let by = m.charge_by(&t, 0).unwrap();
        assert_eq!(by / 3_600_000, 41);
        assert_eq!(m.public().hours_left, Some(50.0));
    }

    /// Night hours are not use: two days left by the clock can be four hours
    /// on a headset.
    #[test]
    fn short_counts_hours_of_use() {
        let t = Thresholds::default();
        let mut m = mouse(60, Some(false));
        m.hours_left = Some(48.0);
        m.hours_in_use = Some(4.0);
        assert_eq!(m.level(&t), Level::Amber);
        assert_eq!(m.public().hours_left, Some(48.0));
        assert_eq!(m.left_words().unwrap(), "2 days left (4 hours of use)");
    }

    /// `coupler volumes --json`, `watch --kind volume` and `status --json`
    /// are contracts too: Freight and Depot read them.
    #[test]
    fn public_drive_and_status_shapes() {
        let vol = crate::drives::Volume {
            id: "uuid:1".into(),
            label: "USB".into(),
            device: "/dev/sdb1".into(),
            mount_point: Some("/media/USB".into()),
            state: crate::drives::VolumeState::Mounted,
            ..Default::default()
        };
        let volume = serde_json::json!({
            "id": "uuid:1",
            "label": "USB",
            "device": "/dev/sdb1",
            "uuid": null,
            "fs_type": null,
            "mount_point": "/media/USB",
            "size_bytes": 0,
            "used_bytes": null,
            "read_only": false,
            "encrypted": false,
            "unlocked": false,
            "state": "mounted",
            "blocker_count": 0
        });
        assert_eq!(serde_json::to_value(vol.public()).unwrap(), volume);
        let s = Snapshot {
            devices: vec![mouse(85, None)],
            lamp: Some("bt:aa".into()),
            bluetooth: Some(true),
            volumes: vec![vol],
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(s.public_status()).unwrap(),
            serde_json::json!({
                "level": "quiet",
                "lamp": serde_json::to_value(s.devices[0].public()).unwrap(),
                "low": 0,
                "connected": 1,
                "bluetooth": true,
                "lights": {"configured": 0, "reachable": 0, "on": false, "preset": null},
                "drives": [volume],
                "flushing_drives": 0,
                "drives_level": "frost"
            })
        );
        use crate::drives::VolumeState as V;
        for (v, name) in [
            (V::Unmounted, "unmounted"),
            (V::Mounted, "mounted"),
            (V::Flushing, "flushing"),
            (V::EjectBlocked, "eject-blocked"),
            (V::Locked, "locked"),
            (V::HeldWhileLocked, "held-while-locked"),
            (V::Error, "error"),
        ] {
            assert_eq!(serde_json::to_value(v).unwrap(), serde_json::json!(name));
        }
    }

    /// The public JSON is a contract: exactly these fields, these names.
    #[test]
    fn public_shape() {
        let d = mouse(85, None);
        let v = serde_json::to_value(d.public()).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "id": "bt:aa",
                "kind": "mouse",
                "name": "Mouse",
                "connected": true,
                "battery_percent": 85,
                "charging": null,
                "hours_left": null
            })
        );
        for k in Kind::ALL {
            assert_eq!(Kind::parse(k.as_str()), Some(k));
            assert_eq!(
                serde_json::to_value(k).unwrap(),
                serde_json::json!(k.as_str())
            );
        }
    }
}
