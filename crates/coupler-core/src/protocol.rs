//! The daemon socket: newline-delimited JSON, one request per line, the
//! same shapes as the other Lamproom daemons (`{"cmd":"toggle","anchor":
//! {...}}`, `{"event":"show",...}`).

use crate::Anchor;
use crate::model::Snapshot;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SubKind {
    /// Snapshots and show/hide events, for the drawer.
    Board,
    /// Waybar JSON lines, already formatted (which lamp: `lamp`).
    Bar,
    /// The public device JSON, one line per device that changed
    /// (`coupler watch --json`).
    Watch,
    /// The public volume JSON, one line per volume that changed
    /// (`coupler watch --json --kind volume`).
    WatchVolumes,
    /// The public phone JSON, one line per phone that changed
    /// (`coupler watch --json --kind phone`).
    WatchPhones,
}

/// Which lamp a bar subscription prints.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Lamp {
    /// The devices: the battery that runs out first.
    #[default]
    Devices,
    /// The key lights, always shown.
    Lights,
    /// The key lights, shown only while they are on.
    LightsOn,
    /// The key lights, shown only while they are off.
    LightsOff,
    /// Removable drives: silent (empty text) when none are present.
    Drives,
}

/// What `coupler light` asks for.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LightAction {
    /// The default preset.
    On,
    Off,
    /// Off when any is on, else the default preset.
    Toggle,
    /// A preset by name.
    Preset(String),
    /// Levels from the Lights tab's sliders: a preset with no name.
    Custom(crate::config::Preset),
}

/// What `coupler headset` asks for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HeadsetAction {
    /// 0 to [`crate::headset::SIDETONE_MAX`].
    Sidetone(u8),
    /// A slot of [`crate::headset::EQ_PRESETS`].
    Eq(u8),
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Snapshot,
    Subscribe {
        kind: SubKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lamp: Option<Lamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    Toggle {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<String>,
    },
    Show {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<String>,
    },
    Hide,
    /// The key lights.
    Light {
        action: LightAction,
    },
    /// The headset's sidetone or EQ preset.
    Headset {
        action: HeadsetAction,
    },
    /// Connects a Bluetooth device, by id (`bt:...`).
    Connect {
        id: String,
    },
    Disconnect {
        id: String,
    },
    /// Writes a preset into config.toml: the settings it carries replace
    /// that preset's, or it is added.
    SavePreset {
        preset: crate::config::Preset,
    },
    /// Bluetooth discovery on or off (the Pair tab open or closed).
    Discover {
        on: bool,
    },
    /// Pairs, optionally trusts, and connects a nearby device, by address.
    Pair {
        address: String,
        #[serde(default = "default_true")]
        auto_trust: bool,
    },
    /// Cancels an active pairing operation and any pending prompt.
    CancelPair,
    /// The answer to a passkey the pairing device shows.
    Confirm {
        accept: bool,
    },
    /// Submits a PIN/passkey (`Some`) or cancels (`None`).
    SubmitPin {
        value: Option<String>,
    },
    /// Sets BlueZ `Trusted` property for a paired device id (`bt:...` or folded headset).
    SetTrusted {
        id: String,
        trusted: bool,
    },
    /// Removes a paired Bluetooth device from BlueZ (`Adapter1.RemoveDevice`).
    Forget {
        id: String,
    },
    /// Removes a paired device, rediscovers it briefly, then pairs and connects again.
    RePair {
        id: String,
        #[serde(default = "default_true")]
        auto_trust: bool,
    },
    /// Starts `bt-dongle-watchdog.service` via systemd/polkit to replug a stuck UB500.
    ResetAdapter,
    /// Starts `bt-force-central.service` via systemd/polkit to switch classic links to central.
    ForceCentral,
    /// Refreshes HCI link roles and sysfs adapter health on demand.
    RefreshDiagnostics,
    /// Reports whether the drawer is currently open (gates Telegraph pairing prompts).
    BoardVisible {
        open: bool,
    },
    /// Mounts a removable volume (or clears its held-while-locked state).
    DriveMount {
        id: String,
        #[serde(default)]
        read_only: bool,
    },
    /// Safely flushes, unmounts, locks (if encrypted), and powers off/ejects a volume.
    /// `id` may be omitted with `quick: true` to eject the single mounted drive.
    DriveEject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default)]
        lazy: bool,
        #[serde(default)]
        quick: bool,
    },
    /// Unlocks an encrypted volume using credential-broker or a passphrase.
    DriveUnlock {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        passphrase: Option<crate::drives::SecretString>,
        #[serde(default)]
        use_broker: bool,
    },
    /// Locks an unmounted LUKS cleartext container.
    DriveLock {
        id: String,
    },
    /// Dismisses a held-while-locked volume without mounting it.
    DriveIgnoreHeld {
        id: String,
    },
    /// Read-only query of processes holding a mount open (never changes state).
    DriveHandles {
        id: String,
    },
    /// Re-scans `/proc` open handles for a volume already in `EjectBlocked`.
    DriveRefreshHandles {
        id: String,
    },
    /// Closes a window or sends SIGTERM/SIGKILL to a process verified to hold
    /// the volume open.
    DriveCloseBlocker {
        id: String,
        pid: u32,
        #[serde(default)]
        force: bool,
    },
    /// Opens the LUKS unlock prompt overlay in the drawer for a volume.
    DrivePromptUnlock {
        id: String,
    },
    /// Cancels an active LUKS unlock prompt overlay.
    DriveCancelUnlock,
    /// Opens the Tier 5 Desk Rig Studio window.
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
    },
    /// Controls the Corsair MM700 RGB doorway mousepad.
    Mat {
        action: crate::mm700::MatAction,
    },
    /// Controls the V4L2 camera (Cam Link 4K).
    Camera {
        action: crate::camera::CameraAction,
    },
    /// Applies a declarative desk scene across Coupler and Points.
    Scene {
        name: String,
    },
    /// Saves or updates a declarative desk scene in config.toml / rig.toml.
    SaveScene {
        scene: crate::config::Scene,
    },
    /// Deletes a declarative desk scene from config.toml / rig.toml.
    DeleteScene {
        name: String,
    },
    /// Saves or updates a V4L2 camera preset in config.toml / rig.toml.
    SaveCameraPreset {
        preset: crate::config::CameraPreset,
    },
    /// Triggers an immediate Android phone reachability refresh.
    PhoneRefresh,
    /// Opens `scrcpy` for one reachable Android phone.
    PhoneMirror {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
    },
    /// Kills whichever `adb` owns port 5037 and starts the preferred SDK `adb`.
    PhoneRestartAdb,
    /// Acquires (or renews for the same holder+pid) an exclusive lease on a phone.
    PhoneClaim {
        target: String,
        holder: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_secs: Option<u64>,
    },
    /// Releases an exclusive lease on a phone.
    PhoneRelease {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<u64>,
        #[serde(default)]
        force: bool,
    },
    /// Stops the daemon, for `coupler restart`.
    Quit,
}

/// The desktop session a click came from, for starting the drawer in it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Session {
    pub wayland_display: Option<String>,
    pub hyprland: Option<String>,
    pub sway: Option<String>,
    pub niri: Option<String>,
    #[serde(default)]
    pub roadbed: Option<String>,
    #[serde(default)]
    pub roadbed_shell: Option<String>,
}

impl Session {
    const VARS: [&'static str; 6] = [
        "WAYLAND_DISPLAY",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "SWAYSOCK",
        "NIRI_SOCKET",
        "ROADBED_SOCKET",
        "ROADBED_SHELL_SOCKET",
    ];

    fn from_lookup(mut get: impl FnMut(&str) -> Option<String>) -> Option<Session> {
        let [w, h, s, n, r, rs] = Self::VARS.map(|v| get(v).filter(|val| !val.is_empty()));
        w.is_some().then_some(Session {
            wayland_display: w,
            hyprland: h,
            sway: s,
            niri: n,
            roadbed: r,
            roadbed_shell: rs,
        })
    }

    /// This process's session, or `None` outside a Wayland one.
    pub fn current() -> Option<Session> {
        Self::from_lookup(|v| std::env::var(v).ok())
    }

    /// The variables to set (or, with `None`, unset) to run something in it.
    pub fn vars(&self) -> [(&'static str, Option<&str>); 6] {
        let values = [
            self.wayland_display.as_deref(),
            self.hyprland.as_deref(),
            self.sway.as_deref(),
            self.niri.as_deref(),
            self.roadbed.as_deref(),
            self.roadbed_shell.as_deref(),
        ];
        std::array::from_fn(|i| (Self::VARS[i], values[i]))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Box<Snapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// What a `light` request did: the preset it set, or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// In a `ping` reply: the daemon's binary was replaced by an upgrade.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// Open handles returned by `Request::DriveHandles`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles: Vec<crate::drives::OpenHandle>,
    /// Canonical volume id resolved by `Request::DriveEject`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,
    /// Phone returned by `Request::PhoneClaim` or `Request::PhoneRelease`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<crate::phones::Phone>,
    /// True when `Request::PhoneClaim` created a new lease instead of renewing/borrowing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lease_created: bool,
}

impl Reply {
    pub fn ok() -> Reply {
        Reply {
            ok: true,
            ..Default::default()
        }
    }

    pub fn err(e: impl ToString) -> Reply {
        Reply {
            ok: false,
            error: Some(e.to_string()),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Snapshot {
        snapshot: Box<Snapshot>,
    },
    Show {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<String>,
    },
    Toggle {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<String>,
    },
    Hide,
    /// Opens the Tier 5 Desk Rig Studio window.
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<String>,
    },
    /// The daemon is going away for good: the drawer exits too.
    Quit,
}

/// How long the daemon gives BlueZ to connect or disconnect a device. A
/// sleeping mouse connects only once it advertises again.
pub const BLUETOOTH_WAIT: Duration = Duration::from_secs(30);

/// How long the daemon gives a sidetone or EQ change: one run of
/// `headsetcontrol` under way, then this one.
pub const HEADSET_WAIT: Duration = Duration::from_secs(15);

impl Request {
    /// How long a client waits for the reply: past BlueZ's own wait for a
    /// connect, a few seconds for everything else.
    pub fn reply_within(&self) -> Duration {
        match self {
            Request::Connect { .. } | Request::Disconnect { .. } => {
                BLUETOOTH_WAIT + Duration::from_secs(5)
            }
            // Pairing waits for the device, a passkey, then a connect.
            Request::Pair { .. } => {
                Duration::from_secs(65) + BLUETOOTH_WAIT + Duration::from_secs(5)
            }
            Request::RePair { .. } => Duration::from_secs(120),
            Request::Headset { .. } => HEADSET_WAIT + Duration::from_secs(3),
            Request::ResetAdapter => Duration::from_secs(90),
            Request::ForceCentral => Duration::from_secs(20),
            Request::DriveEject { .. } => Duration::from_secs(30),
            Request::DriveUnlock { .. } => Duration::from_secs(125),
            Request::DriveMount { .. } | Request::DriveLock { .. } => Duration::from_secs(30),
            Request::Scene { .. } => Duration::from_secs(20),
            Request::PhoneRefresh | Request::PhoneRestartAdb => Duration::from_secs(20),
            Request::PhoneMirror { .. }
            | Request::PhoneClaim { .. }
            | Request::PhoneRelease { .. } => Duration::from_secs(12),
            Request::Mat { .. }
            | Request::Camera { .. }
            | Request::SaveScene { .. }
            | Request::DeleteScene { .. }
            | Request::SaveCameraPreset { .. }
            | Request::CancelPair
            | Request::SubmitPin { .. }
            | Request::SetTrusted { .. }
            | Request::Forget { .. }
            | Request::DriveIgnoreHeld { .. }
            | Request::DriveHandles { .. }
            | Request::DriveRefreshHandles { .. }
            | Request::DriveCloseBlocker { .. }
            | Request::DrivePromptUnlock { .. }
            | Request::DriveCancelUnlock => Duration::from_secs(10),
            _ => Duration::from_secs(5),
        }
    }
}

/// Result of probing the daemon socket with [`Request::Ping`].
pub enum Probe {
    /// Cannot connect to the socket: the daemon is not running.
    Down,
    /// Connected, and the daemon reported its binary was replaced.
    Stale,
    /// Connected, current, and ready to reuse for the next request.
    Ready(BufReader<crate::transport::Stream>),
    /// Connected, but the ping itself failed or timed out.
    Unresponsive,
}

/// Connects and sends [`Request::Ping`], keeping the socket open when the
/// daemon is running and current so callers avoid reconnecting.
pub fn probe(timeout: Duration) -> Probe {
    let path = crate::paths::socket_path();
    let Ok(s) = crate::transport::connect_to(&path, Some(timeout)) else {
        return Probe::Down;
    };
    let mut reader = BufReader::new(s);
    match exchange_on(&mut reader, &Request::Ping) {
        Ok(r) if r.stale => Probe::Stale,
        Ok(_) => Probe::Ready(reader),
        Err(_) => Probe::Unresponsive,
    }
}

/// Sends one request on an already connected stream returned by [`probe`].
pub fn request_on(
    reader: &mut BufReader<crate::transport::Stream>,
    req: &Request,
) -> Result<Reply> {
    let s = reader.get_ref();
    s.set_read_timeout(Some(req.reply_within()))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    exchange_on(reader, req)
}

/// Sends one request and reads one reply, waiting at most `timeout`.
pub fn request_within(req: &Request, timeout: Duration) -> Result<Reply> {
    let path = crate::paths::socket_path();
    exchange(crate::transport::connect_to(&path, Some(timeout))?, req)
}

/// Sends one request and reads one reply, with the friendly error when the
/// daemon is not running.
pub fn request(req: &Request) -> Result<Reply> {
    let s = crate::transport::connect()?;
    s.set_read_timeout(Some(req.reply_within()))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    exchange(s, req)
}

fn exchange(s: crate::transport::Stream, req: &Request) -> Result<Reply> {
    let mut reader = BufReader::new(s);
    exchange_on(&mut reader, req)
}

fn exchange_on(reader: &mut BufReader<crate::transport::Stream>, req: &Request) -> Result<Reply> {
    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    let write_res = reader.get_mut().write_all(line.as_bytes());
    crate::drives::zeroize_string(&mut line);
    write_res?;
    let mut out = String::new();
    reader.read_line(&mut out).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            anyhow!("the daemon did not answer")
        }
        _ => e.into(),
    })?;
    serde_json::from_str(&out).map_err(|e| anyhow!("bad reply from daemon: {e}"))
}

/// The request that subscribes, as one line with its newline.
pub fn subscribe_line(kind: SubKind, lamp: Option<Lamp>) -> String {
    let mut line = serde_json::to_string(&Request::Subscribe {
        kind,
        lamp,
        version: Some(crate::version()),
    })
    .expect("a request always serializes");
    line.push('\n');
    line
}

/// Subscribes and yields raw lines until the daemon goes away.
pub fn subscribe_raw(
    kind: SubKind,
    lamp: Option<Lamp>,
) -> Result<impl Iterator<Item = std::io::Result<String>>> {
    Ok(subscribe_raw_timeout(kind, lamp, None)?.lines())
}

/// Subscribes with an optional socket read timeout, returning the buffered
/// reader so callers can enforce overall deadlines even when no lines arrive.
pub fn subscribe_raw_timeout(
    kind: SubKind,
    lamp: Option<Lamp>,
    read_timeout: Option<Duration>,
) -> Result<BufReader<crate::transport::Stream>> {
    let mut s = crate::transport::connect()?;
    s.set_read_timeout(read_timeout)?;
    s.write_all(subscribe_line(kind, lamp).as_bytes())?;
    Ok(BufReader::new(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_replies_outwait_bluez() {
        let c = Request::Connect { id: "bt:aa".into() };
        assert!(c.reply_within() > BLUETOOTH_WAIT);
        assert!(Request::Disconnect { id: "bt:aa".into() }.reply_within() > BLUETOOTH_WAIT);
        assert!(Request::Ping.reply_within() < BLUETOOTH_WAIT);
    }

    #[test]
    fn request_shapes() {
        let r: Request = serde_json::from_str(r#"{"cmd":"toggle"}"#).unwrap();
        assert_eq!(
            r,
            Request::Toggle {
                anchor: None,
                session: None,
                tab: None,
            }
        );
        let s = serde_json::to_string(&Request::Light {
            action: LightAction::Preset("camera".into()),
        })
        .unwrap();
        assert_eq!(s, r#"{"cmd":"light","action":{"preset":"camera"}}"#);
        let r: Request = serde_json::from_str(r#"{"cmd":"light","action":"toggle"}"#).unwrap();
        assert_eq!(
            r,
            Request::Light {
                action: LightAction::Toggle
            }
        );
        let s = serde_json::to_string(&Request::Headset {
            action: HeadsetAction::Sidetone(64),
        })
        .unwrap();
        assert_eq!(s, r#"{"cmd":"headset","action":{"sidetone":64}}"#);
        let s = serde_json::to_string(&Request::Connect { id: "bt:aa".into() }).unwrap();
        assert_eq!(s, r#"{"cmd":"connect","id":"bt:aa"}"#);
        let line = subscribe_line(SubKind::Bar, Some(Lamp::LightsOn));
        assert!(
            line.contains(r#""kind":"bar","lamp":"lights-on""#),
            "{line}"
        );
        // Backwards compatibility: old pair payloads without auto_trust default to true.
        let p: Request = serde_json::from_str(r#"{"cmd":"pair","address":"AA:BB"}"#).unwrap();
        assert_eq!(
            p,
            Request::Pair {
                address: "AA:BB".into(),
                auto_trust: true
            }
        );
        let pin: Request = serde_json::from_str(r#"{"cmd":"submit_pin","value":"0000"}"#).unwrap();
        assert_eq!(
            pin,
            Request::SubmitPin {
                value: Some("0000".into())
            }
        );
    }

    #[test]
    fn event_shapes() {
        assert_eq!(
            serde_json::to_string(&Event::Hide).unwrap(),
            r#"{"event":"hide"}"#
        );
        assert_eq!(
            serde_json::to_string(&Event::Open {
                view: Some("scenes".into())
            })
            .unwrap(),
            r#"{"event":"open","view":"scenes"}"#
        );
        assert_eq!(
            serde_json::to_string(&Reply::ok()).unwrap(),
            r#"{"ok":true}"#
        );
        let s = serde_json::to_string(&Request::Mat {
            action: crate::mm700::MatAction::Auto,
        })
        .unwrap();
        assert_eq!(s, r#"{"cmd":"mat","action":"auto"}"#);
        let s = serde_json::to_string(&Request::Scene {
            name: "call".into(),
        })
        .unwrap();
        assert_eq!(s, r#"{"cmd":"scene","name":"call"}"#);
        assert!(Request::Scene { name: "x".into() }.reply_within() >= Duration::from_secs(20));
    }

    #[test]
    fn session_handles_roadbed_sockets_and_backwards_compat() {
        let old: Session =
            serde_json::from_str(r#"{"wayland_display":"wayland-1","niri":"/tmp/niri.sock"}"#)
                .unwrap();
        assert_eq!(old.wayland_display.as_deref(), Some("wayland-1"));
        assert_eq!(old.niri.as_deref(), Some("/tmp/niri.sock"));
        assert_eq!(old.roadbed, None);
        assert_eq!(old.roadbed_shell, None);

        assert_eq!(Session::from_lookup(|_| None), None);
        assert_eq!(
            Session::from_lookup(|k| (k == "WAYLAND_DISPLAY").then(|| "".into())),
            None
        );

        let sess = Session::from_lookup(|k| match k {
            "WAYLAND_DISPLAY" => Some("wayland-1".into()),
            "ROADBED_SOCKET" => Some("/run/user/1000/roadbed.wayland-1.42.sock".into()),
            "ROADBED_SHELL_SOCKET" => Some("/run/user/1000/roadbed-shell.sock".into()),
            "NIRI_SOCKET" => Some("".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(sess.niri, None);
        assert_eq!(
            sess.roadbed.as_deref(),
            Some("/run/user/1000/roadbed.wayland-1.42.sock")
        );
        assert_eq!(
            sess.roadbed_shell.as_deref(),
            Some("/run/user/1000/roadbed-shell.sock")
        );
        assert_eq!(
            sess.vars(),
            [
                ("WAYLAND_DISPLAY", Some("wayland-1")),
                ("HYPRLAND_INSTANCE_SIGNATURE", None),
                ("SWAYSOCK", None),
                ("NIRI_SOCKET", None),
                (
                    "ROADBED_SOCKET",
                    Some("/run/user/1000/roadbed.wayland-1.42.sock")
                ),
                (
                    "ROADBED_SHELL_SOCKET",
                    Some("/run/user/1000/roadbed-shell.sock")
                ),
            ]
        );

        let json = serde_json::to_string(&sess).unwrap();
        let back: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(back, sess);
    }
}
