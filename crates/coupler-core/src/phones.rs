//! Android phone reachability, adb output parsing, and lease state.
//!
//! No I/O here: the daemon runs `adb` and reads `/proc`, then passes the raw
//! text into these parsers and [`merge_phones`].

use crate::config::PhoneConfig;
use crate::sources::clean;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Marker printed between shell sections in a single-shot `adb shell` probe.
pub const PROBE_DELIM: &str = "__COUPLER_PROBE__";

/// Default adb server TCP port.
pub const ADB_PORT: u16 = 5037;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PhoneState {
    Ready,
    Unauthorized,
    Offline,
    Other,
    #[default]
    Missing,
}

impl PhoneState {
    pub fn as_str(self) -> &'static str {
        match self {
            PhoneState::Ready => "ready",
            PhoneState::Unauthorized => "unauthorized",
            PhoneState::Offline => "offline",
            PhoneState::Other => "other",
            PhoneState::Missing => "missing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PhoneTransport {
    Usb,
    Wireless,
    Emulator,
    #[default]
    Unknown,
}

impl PhoneTransport {
    pub fn label(self) -> &'static str {
        match self {
            PhoneTransport::Usb => "USB",
            PhoneTransport::Wireless => "Wi-Fi",
            PhoneTransport::Emulator => "emulator",
            PhoneTransport::Unknown => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScreenState {
    AwakeUnlocked,
    AwakeLocked,
    Asleep,
}

impl ScreenState {
    pub fn label(self) -> &'static str {
        match self {
            ScreenState::AwakeUnlocked => "unlocked",
            ScreenState::AwakeLocked => "locked",
            ScreenState::Asleep => "asleep",
        }
    }
}

/// Active exclusive lease on a phone for multi-agent coordination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneLease {
    pub holder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Field 22 (`starttime`) from `/proc/<pid>/stat` to detect PID reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_start_ticks: Option<u64>,
    /// Monotonic token uniquely identifying this lease instance.
    #[serde(default)]
    pub token: u64,
    pub since_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    /// Phone name captured at claim time so leases remain releasable if unplugged.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phone_name: String,
    /// Phone serial captured at claim time so leases remain releasable if unplugged.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phone_serial: String,
    /// Hardware serial (or emulator adb serial) once known, so leases follow
    /// the physical phone across id or transport changes without crossing DHCP reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_serial: Option<String>,
}

/// Reported when the `adb` binary owning port 5037 differs from the preferred SDK binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdbMismatch {
    pub running: String,
    pub expected: String,
}

/// One physical Android phone or emulator as Coupler tracks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Phone {
    pub id: String,
    pub name: String,
    pub serial: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_level: Option<u32>,
    pub state: PhoneState,
    pub reachable: bool,
    pub transport: PhoneTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charging: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<ScreenState>,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub wireless_hint: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_needed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_by: Option<PhoneLease>,
    #[serde(default)]
    pub since: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
    /// All raw adb serials folded into this entry (kept in memory for lease tracking).
    #[serde(skip)]
    pub folded_serials: Vec<String>,
}

/// Full phone-subsystem state carried on [`crate::model::Snapshot`] and printed
/// by `coupler phones --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PhonesState {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adb_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_exe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adb_mismatch: Option<AdbMismatch>,
    #[serde(default)]
    pub scrcpy_available: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phones: Vec<Phone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One row parsed from `adb devices -l`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RawAdbDevice {
    pub serial: String,
    pub state: PhoneState,
    pub model: Option<String>,
    pub device: Option<String>,
    pub product: Option<String>,
}

/// One row parsed from `adb mdns services`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdnsService {
    pub instance: String,
    pub reg_type: String,
    pub endpoint: String,
}

/// Parsed output of the single-shot per-device `adb shell` probe.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceProbe {
    pub model: Option<String>,
    pub android_version: Option<String>,
    pub api_level: Option<u32>,
    pub serialno: Option<String>,
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    pub screen: Option<ScreenState>,
}

fn strip_mdns_conflict_suffix(instance: &str) -> &str {
    let trimmed = instance.trim();
    if let Some((head, rest)) = trimmed.rsplit_once(" (")
        && let Some(digits) = rest.strip_suffix(')')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        return head.trim_end();
    }
    trimmed
}

/// Extracts the hardware serial from a USB or wireless mDNS adb serial.
/// Returns `None` for bare TCP `ip:port` targets (resolved via `ro.serialno`).
pub fn canonical_serial(adb_serial: &str) -> Option<String> {
    let s = adb_serial.trim();
    if s.is_empty() {
        return None;
    }
    if s.starts_with("emulator-") {
        return Some(s.to_string());
    }
    if let Some(rest) = s.strip_prefix("adb-")
        && let Some((instance, _service)) = rest.split_once('.')
        && let Some((serial, _suffix)) = strip_mdns_conflict_suffix(instance).rsplit_once('-')
        && !serial.is_empty()
    {
        return Some(serial.to_string());
    }
    if s.contains(':') {
        return None;
    }
    Some(s.to_string())
}

pub fn classify_transport(adb_serial: &str) -> PhoneTransport {
    let s = adb_serial.trim();
    if s.starts_with("emulator-") {
        PhoneTransport::Emulator
    } else if s.contains("._adb-tls-connect._tcp")
        || s.contains("._adb-tls-pairing._tcp")
        || s.contains("._adb._tcp")
        || s.contains(':')
    {
        PhoneTransport::Wireless
    } else if s.is_empty() {
        PhoneTransport::Unknown
    } else {
        PhoneTransport::Usb
    }
}

/// Returns the host portion of an `ip:port` or `[ipv6]:port` endpoint.
pub fn endpoint_host(endpoint: &str) -> &str {
    let e = endpoint.trim();
    if let Some(rest) = e.strip_prefix('[')
        && let Some((host, _)) = rest.split_once(']')
    {
        return host;
    }
    match e.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => e,
    }
}

fn clean_model(raw: &str) -> Option<String> {
    let c = clean(&raw.replace('_', " "));
    (!c.is_empty()).then_some(c)
}

fn parse_device_state_token(tok: &str) -> Option<PhoneState> {
    match tok {
        "device" => Some(PhoneState::Ready),
        "unauthorized" => Some(PhoneState::Unauthorized),
        "offline" => Some(PhoneState::Offline),
        "bootloader" | "recovery" | "sideload" | "authorizing" | "connecting" => {
            Some(PhoneState::Other)
        }
        _ => None,
    }
}

/// Parses `adb devices -l`, preserving spaces inside mDNS conflict names such
/// as `adb-SERIAL-abc (2)._adb-tls-connect._tcp`.
pub fn parse_adb_devices(output: &str) -> Vec<RawAdbDevice> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") || trimmed.starts_with('*')
        {
            continue;
        }
        let tokens: Vec<(&str, usize)> = {
            let mut v = Vec::new();
            let mut i = 0;
            let bytes = trimmed.as_bytes();
            while i < bytes.len() {
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if start < i {
                    v.push((&trimmed[start..i], start));
                }
            }
            v
        };
        if tokens.len() < 2 {
            continue;
        }
        // Walk backwards past trailing `key:value` metadata tokens.
        let mut meta_start = tokens.len();
        while meta_start > 1 && tokens[meta_start - 1].0.contains(':') {
            meta_start -= 1;
        }

        let (serial_end, state, kv_start) = if meta_start >= 2
            && tokens[meta_start - 2].0 == "no"
            && tokens[meta_start - 1].0 == "permissions"
        {
            (
                tokens[meta_start - 2].1,
                PhoneState::Unauthorized,
                meta_start,
            )
        } else if let Some(pos) = tokens
            .iter()
            .enumerate()
            .skip(1)
            .take(meta_start.saturating_sub(1))
            .rev()
            .find_map(|(idx, (tok, _))| parse_device_state_token(tok).map(|st| (idx, st)))
        {
            (tokens[pos.0].1, pos.1, pos.0 + 1)
        } else if let Some(idx) = (1..tokens.len().saturating_sub(1))
            .find(|&i| tokens[i].0 == "no" && tokens[i + 1].0 == "permissions")
        {
            (tokens[idx].1, PhoneState::Unauthorized, tokens.len())
        } else if meta_start >= 2 {
            (tokens[meta_start - 1].1, PhoneState::Other, meta_start)
        } else {
            continue;
        };

        let serial = trimmed[..serial_end].trim_end();
        if serial.is_empty() {
            continue;
        }
        let mut model = None;
        let mut device = None;
        let mut product = None;
        for (kv, _) in &tokens[kv_start..] {
            if let Some(v) = kv.strip_prefix("model:") {
                model = clean_model(v);
            } else if let Some(v) = kv.strip_prefix("device:") {
                let c = clean(v);
                if !c.is_empty() {
                    device = Some(c);
                }
            } else if let Some(v) = kv.strip_prefix("product:") {
                let c = clean(v);
                if !c.is_empty() {
                    product = Some(c);
                }
            }
        }
        out.push(RawAdbDevice {
            serial: serial.to_string(),
            state,
            model,
            device,
            product,
        });
    }
    out
}

/// Parses `adb mdns services`, keeping connectable adb services and preserving
/// spaces in Avahi conflict instance names (`adb-SERIAL-abc (2)`).
pub fn parse_mdns_services(output: &str) -> Vec<MdnsService> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("List of discovered")
            || trimmed.starts_with('*')
        {
            continue;
        }
        let (instance, reg_type, endpoint) = if trimmed.contains('\t') {
            let cols: Vec<&str> = trimmed
                .split('\t')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if cols.len() < 3 {
                continue;
            }
            (cols[0], cols[1], cols[2])
        } else {
            let Some((inst, rest)) = ["_adb-tls-connect._tcp", "_adb._tcp"]
                .iter()
                .find_map(|reg| trimmed.split_once(reg).map(|(a, b)| (a, (*reg, b))))
            else {
                continue;
            };
            let ep = rest.1.split_whitespace().next().unwrap_or("");
            if ep.is_empty() {
                continue;
            }
            (inst.trim_end(), rest.0, ep)
        };
        if !matches!(reg_type, "_adb-tls-connect._tcp" | "_adb._tcp") {
            continue;
        }
        out.push(MdnsService {
            instance: instance.to_string(),
            reg_type: reg_type.to_string(),
            endpoint: endpoint.to_string(),
        });
    }
    out
}

fn parse_bool_field(val: &str) -> Option<bool> {
    match val.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_battery(section: &str) -> (Option<u8>, Option<bool>) {
    let mut level: Option<i64> = None;
    let mut scale: Option<i64> = None;
    let mut status: Option<i64> = None;
    let mut powered = false;
    let mut saw_powered = false;

    for line in section.lines() {
        let trimmed = line.trim();
        let Some((k, v)) = trimmed.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "level" => level = val.parse().ok(),
            "scale" => scale = val.parse().ok(),
            "status" => status = val.parse().ok(),
            "AC powered" | "USB powered" | "Wireless powered" | "Dock powered" => {
                if let Some(b) = parse_bool_field(val) {
                    saw_powered = true;
                    if b {
                        powered = true;
                    }
                }
            }
            _ => {}
        }
    }

    let pct = level.map(|lvl| {
        let scaled = match scale {
            Some(sc) if sc > 0 && sc != 100 => (lvl * 100) / sc,
            _ => lvl,
        };
        scaled.clamp(0, 100) as u8
    });
    let charging = if powered || status == Some(2) {
        Some(true)
    } else if saw_powered || status.is_some() {
        Some(false)
    } else {
        None
    };
    (pct, charging)
}

fn parse_screen(power_section: &str, policy_section: &str) -> Option<ScreenState> {
    let mut asleep = false;
    let mut awake = false;
    for line in power_section.lines() {
        let t = line.trim();
        if t.contains("mWakefulness=Asleep")
            || t.contains("mWakefulness=Dozing")
            || t == "mWakefulness=0"
            || t == "mWakefulness=3"
        {
            asleep = true;
        } else if t.contains("mWakefulness=Awake") || t == "mWakefulness=1" {
            awake = true;
        }
    }

    let mut keyguard_showing: Option<bool> = None;
    let mut policy_off = false;
    let mut policy_on = false;
    for line in policy_section.lines() {
        let t = line.trim();
        if t.contains("screenState=SCREEN_STATE_OFF")
            || t.contains("screenState=SCREEN_STATE_DOZING")
        {
            policy_off = true;
        } else if t.contains("screenState=SCREEN_STATE_ON") {
            policy_on = true;
        }
        if t.contains("showing=true")
            || t.contains("isStatusBarKeyguard=true")
            || t.contains("mInputRestricted=true")
        {
            keyguard_showing = Some(true);
        } else if (t.contains("showing=false") || t.contains("isStatusBarKeyguard=false"))
            && keyguard_showing.is_none()
        {
            keyguard_showing = Some(false);
        }
    }

    if asleep || policy_off {
        Some(ScreenState::Asleep)
    } else if keyguard_showing == Some(true) {
        Some(ScreenState::AwakeLocked)
    } else if awake || policy_on {
        Some(ScreenState::AwakeUnlocked)
    } else {
        None
    }
}

/// Parses the 7 `PROBE_DELIM`-delimited sections from one `adb shell` probe.
pub fn parse_device_probe(output: &str) -> DeviceProbe {
    let sections: Vec<&str> = output.split(PROBE_DELIM).collect();
    let get = |i: usize| sections.get(i).map(|s| s.trim()).unwrap_or("");
    let model = {
        let m = clean(get(0));
        (!m.is_empty()).then_some(m)
    };
    let android_version = {
        let v = clean(get(1));
        (!v.is_empty()).then_some(v)
    };
    let api_level = get(2).parse::<u32>().ok();
    let serialno = {
        let s = clean(get(3));
        (!s.is_empty()).then_some(s)
    };
    let (battery_percent, charging) = parse_battery(get(4));
    let screen = parse_screen(get(5), get(6));
    DeviceProbe {
        model,
        android_version,
        api_level,
        serialno,
        battery_percent,
        charging,
        screen,
    }
}

/// Parses `/proc/net/tcp` or `/proc/net/tcp6` and returns socket inodes in
/// `LISTEN` (`0A`) state on `port`.
pub fn parse_proc_tcp_listen_inodes(proc_net_tcp: &str, port: u16) -> Vec<u64> {
    let suffix = format!(":{port:04X}");
    let mut inodes = Vec::new();
    for line in proc_net_tcp.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let local = cols[1];
        let state = cols[3];
        if state == "0A"
            && local.len() >= suffix.len()
            && local[local.len() - suffix.len()..].eq_ignore_ascii_case(&suffix)
            && let Ok(ino) = cols[9].parse::<u64>()
            && ino > 0
        {
            inodes.push(ino);
        }
    }
    inodes
}

fn config_id(c: &PhoneConfig) -> String {
    if let Some(s) = c.serial.as_deref().filter(|s| !s.trim().is_empty()) {
        return format!("phone:{}", s.trim().to_ascii_lowercase());
    }
    let slug: String = c
        .name
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    format!("phone:{}", slug.trim_matches('-'))
}

fn state_rank(s: PhoneState) -> u8 {
    match s {
        PhoneState::Ready => 0,
        PhoneState::Unauthorized | PhoneState::Offline | PhoneState::Other => 1,
        PhoneState::Missing => 2,
    }
}

fn transport_rank(t: PhoneTransport) -> u8 {
    match t {
        PhoneTransport::Usb => 0,
        PhoneTransport::Wireless => 1,
        PhoneTransport::Emulator => 2,
        PhoneTransport::Unknown => 3,
    }
}

fn mdns_endpoint_for(adb_serial: &str, mdns: &[MdnsService]) -> Option<String> {
    if let Some((instance, _)) = adb_serial.split_once('.')
        && let Some(svc) = mdns
            .iter()
            .find(|m| m.instance.eq_ignore_ascii_case(instance))
    {
        return Some(svc.endpoint.clone());
    }
    if adb_serial.contains(':') && !adb_serial.starts_with("emulator-") {
        return Some(adb_serial.to_string());
    }
    None
}

fn action_for(
    state: PhoneState,
    screen: Option<ScreenState>,
    wireless_hint: bool,
) -> Option<String> {
    match state {
        PhoneState::Ready => match screen {
            Some(ScreenState::Asleep) => {
                Some("screen is asleep (screencap may return black; wake or stayon)".into())
            }
            Some(ScreenState::AwakeLocked) => {
                Some("screen is locked (unlock on device if UI interaction is needed)".into())
            }
            _ => None,
        },
        PhoneState::Unauthorized => Some("accept the USB debugging prompt on the phone".into()),
        PhoneState::Offline => Some("replug the USB cable or re-toggle Wireless debugging".into()),
        PhoneState::Other => Some("check adb state on the phone".into()),
        PhoneState::Missing => Some(if wireless_hint {
            "unreachable over Wi-Fi (check phone VPN or Wireless debugging)".into()
        } else {
            "not connected".into()
        }),
    }
}

/// Merges configured `[[phone]]` entries, live `adb devices -l` rows, mDNS
/// endpoints, per-device shell probes, active leases, and previous timestamps
/// into one sorted list where each physical phone appears once.
///
/// `known_serials` persists adb-serial -> hardware-serial mappings across
/// polls for non-emulator rows (including aliases that lost a fold tie and
/// later go offline or time out during probing).
#[allow(clippy::too_many_arguments)]
pub fn merge_phones(
    configured: &[PhoneConfig],
    raw: &[RawAdbDevice],
    mdns: &[MdnsService],
    probes: &BTreeMap<String, DeviceProbe>,
    leases: &BTreeMap<String, PhoneLease>,
    prev: &[Phone],
    known_serials: &mut BTreeMap<String, String>,
    now: u64,
) -> Vec<Phone> {
    struct FoldedDevice {
        serial: String,
        hardware_serial: Option<String>,
        model: Option<String>,
        android_version: Option<String>,
        api_level: Option<u32>,
        state: PhoneState,
        transport: PhoneTransport,
        endpoint: Option<String>,
        battery_percent: Option<u8>,
        charging: Option<bool>,
        screen: Option<ScreenState>,
        saw_wireless: bool,
        folded_serials: Vec<String>,
    }

    struct Entry {
        phone: Phone,
        cfg_idx: Option<usize>,
    }

    let raw_keys: std::collections::HashSet<String> =
        raw.iter().map(|r| r.serial.to_ascii_lowercase()).collect();

    // Seed persistent serial -> hardware_serial mappings from non-missing prev rows.
    for p in prev {
        if p.state != PhoneState::Missing
            && p.transport != PhoneTransport::Emulator
            && let Some(hs) = &p.hardware_serial
            && !p.serial.is_empty()
        {
            known_serials
                .entry(p.serial.to_ascii_lowercase())
                .or_insert_with(|| hs.clone());
        }
    }

    // Pass 1: fold raw adb rows by physical identity BEFORE config matching.
    // Emulators are always keyed by adb serial so identical ro.serialno values
    // never collide.
    let mut folded_map: BTreeMap<String, FoldedDevice> = BTreeMap::new();
    for r in raw {
        let probe = probes.get(&r.serial);
        let transport = classify_transport(&r.serial);
        let key = r.serial.to_ascii_lowercase();
        let hw_serial = if transport == PhoneTransport::Emulator {
            Some(r.serial.clone())
        } else if let Some(hs) = probe.and_then(|p| p.serialno.clone()) {
            known_serials.insert(key, hs.clone());
            Some(hs)
        } else if let Some(hs) = known_serials.get(&key).cloned() {
            Some(hs)
        } else if let Some(hs) = canonical_serial(&r.serial) {
            known_serials.insert(key, hs.clone());
            Some(hs)
        } else {
            None
        };
        let fold_key = if let Some(hs) = &hw_serial {
            format!("hw:{}", hs.to_ascii_lowercase())
        } else {
            format!("raw:{}", r.serial.to_ascii_lowercase())
        };
        let cand = FoldedDevice {
            serial: r.serial.clone(),
            hardware_serial: hw_serial,
            model: probe
                .and_then(|p| p.model.clone())
                .or_else(|| r.model.clone()),
            android_version: probe.and_then(|p| p.android_version.clone()),
            api_level: probe.and_then(|p| p.api_level),
            state: r.state,
            transport,
            endpoint: mdns_endpoint_for(&r.serial, mdns),
            battery_percent: probe.and_then(|p| p.battery_percent),
            charging: probe.and_then(|p| p.charging),
            screen: probe.and_then(|p| p.screen),
            saw_wireless: transport == PhoneTransport::Wireless,
            folded_serials: vec![r.serial.clone()],
        };

        if let Some(ex) = folded_map.get_mut(&fold_key) {
            ex.saw_wireless |= cand.saw_wireless;
            for s in &cand.folded_serials {
                if !ex.folded_serials.iter().any(|e| e.eq_ignore_ascii_case(s)) {
                    ex.folded_serials.push(s.clone());
                }
            }
            ex.folded_serials.sort_by_key(|s| s.to_ascii_lowercase());
            let cur_rank = (state_rank(ex.state), transport_rank(ex.transport));
            let new_rank = (state_rank(cand.state), transport_rank(cand.transport));
            if new_rank < cur_rank {
                ex.serial = cand.serial;
                ex.state = cand.state;
                ex.transport = cand.transport;
                ex.hardware_serial = cand.hardware_serial.or(ex.hardware_serial.take());
                ex.model = cand.model.or(ex.model.take());
                ex.android_version = cand.android_version.or(ex.android_version.take());
                ex.api_level = cand.api_level.or(ex.api_level);
                ex.endpoint = cand.endpoint.or(ex.endpoint.take());
                ex.battery_percent = cand.battery_percent.or(ex.battery_percent);
                ex.charging = cand.charging.or(ex.charging);
                ex.screen = cand.screen.or(ex.screen);
            } else {
                if ex.hardware_serial.is_none() {
                    ex.hardware_serial = cand.hardware_serial;
                }
                if ex.model.is_none() {
                    ex.model = cand.model;
                }
                if ex.android_version.is_none() {
                    ex.android_version = cand.android_version;
                }
                if ex.api_level.is_none() {
                    ex.api_level = cand.api_level;
                }
                if ex.endpoint.is_none() {
                    ex.endpoint = cand.endpoint;
                }
                if ex.battery_percent.is_none() {
                    ex.battery_percent = cand.battery_percent;
                }
                if ex.charging.is_none() {
                    ex.charging = cand.charging;
                }
                if ex.screen.is_none() {
                    ex.screen = cand.screen;
                }
            }
        } else {
            folded_map.insert(fold_key, cand);
        }
    }

    // Drop remembered serials once absent from a successful `adb devices` listing
    // so a later unprobed device at the same address is not misattributed (R3).
    known_serials.retain(|k, _| raw_keys.contains(k));

    // Pass 2: match folded devices against [[phone]] - serial first, then
    // address only when either serial is unknown (never overriding a conflicting
    // known serial on DHCP IP reuse).
    let devices: Vec<FoldedDevice> = folded_map.into_values().collect();
    let mut matched_dev: Vec<Option<usize>> = vec![None; devices.len()];
    let mut matched_cfg = vec![false; configured.len()];

    for (di, dev) in devices.iter().enumerate() {
        let Some(hs) = dev.hardware_serial.as_deref() else {
            continue;
        };
        if let Some((ci, _)) = configured.iter().enumerate().find(|(ci, c)| {
            !matched_cfg[*ci]
                && c.serial
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|cs| cs.eq_ignore_ascii_case(hs))
        }) {
            matched_dev[di] = Some(ci);
            matched_cfg[ci] = true;
        }
    }

    for (di, dev) in devices.iter().enumerate() {
        if matched_dev[di].is_some() {
            continue;
        }
        let Some(host) = dev.endpoint.as_deref().map(endpoint_host) else {
            continue;
        };
        if let Some((ci, _)) = configured.iter().enumerate().find(|(ci, c)| {
            if matched_cfg[*ci] {
                return false;
            }
            let cfg_serial = c.serial.as_deref().map(str::trim).filter(|s| !s.is_empty());
            if cfg_serial.is_some() && dev.hardware_serial.is_some() {
                return false;
            }
            c.address
                .as_deref()
                .map(endpoint_host)
                .filter(|s| !s.is_empty())
                .is_some_and(|ca| ca.eq_ignore_ascii_case(host))
        }) {
            matched_dev[di] = Some(ci);
            matched_cfg[ci] = true;
        }
    }

    let mut entries: Vec<Entry> = Vec::new();
    for (di, dev) in devices.into_iter().enumerate() {
        let cfg_idx = matched_dev[di];
        let cfg_entry = cfg_idx.map(|i| &configured[i]);
        let id = if let Some(c) = cfg_entry {
            config_id(c)
        } else if let Some(hs) = &dev.hardware_serial {
            format!("phone:{}", hs.to_ascii_lowercase())
        } else {
            format!("phone:{}", dev.serial.to_ascii_lowercase())
        };
        let name = cfg_entry
            .map(|c| clean(&c.name))
            .filter(|s| !s.is_empty())
            .or_else(|| dev.model.clone())
            .or_else(|| dev.hardware_serial.clone())
            .unwrap_or_else(|| clean(&dev.serial));
        let wireless_hint =
            cfg_entry.is_some_and(|c| c.wireless || c.address.is_some()) || dev.saw_wireless;
        let action_needed = action_for(dev.state, dev.screen, wireless_hint);
        entries.push(Entry {
            phone: Phone {
                id: id.clone(),
                name,
                serial: dev.serial,
                hardware_serial: dev.hardware_serial,
                model: dev.model,
                android_version: dev.android_version,
                api_level: dev.api_level,
                state: dev.state,
                reachable: dev.state == PhoneState::Ready,
                transport: dev.transport,
                endpoint: dev.endpoint,
                battery_percent: dev.battery_percent,
                charging: dev.charging,
                screen: dev.screen,
                configured: cfg_entry.is_some(),
                wireless_hint,
                action_needed,
                locked_by: leases.get(&id).cloned(),
                since: now,
                removed: false,
                folded_serials: dev.folded_serials,
            },
            cfg_idx,
        });
    }

    // Add missing configured [[phone]] rows.
    for (idx, c) in configured.iter().enumerate() {
        if matched_cfg[idx] {
            continue;
        }
        let id = config_id(c);
        let wireless_hint = c.wireless || c.address.is_some();
        let serial = c
            .serial
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| c.address.as_deref().map(str::trim))
            .unwrap_or("")
            .to_string();
        entries.push(Entry {
            phone: Phone {
                id: id.clone(),
                name: clean(&c.name),
                serial,
                hardware_serial: c
                    .serial
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                model: None,
                android_version: None,
                api_level: None,
                state: PhoneState::Missing,
                reachable: false,
                transport: if wireless_hint {
                    PhoneTransport::Wireless
                } else {
                    PhoneTransport::Unknown
                },
                endpoint: c
                    .address
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                battery_percent: None,
                charging: None,
                screen: None,
                configured: true,
                wireless_hint,
                action_needed: action_for(PhoneState::Missing, None, wireless_hint),
                locked_by: leases.get(&id).cloned(),
                since: now,
                removed: false,
                folded_serials: Vec::new(),
            },
            cfg_idx: Some(idx),
        });
    }

    for entry in &mut entries {
        if let Some(old) = prev.iter().find(|p| p.id == entry.phone.id)
            && old.state == entry.phone.state
        {
            entry.phone.since = old.since;
        }
    }

    entries.sort_by(|a, b| {
        state_rank(a.phone.state)
            .cmp(&state_rank(b.phone.state))
            .then_with(|| match (a.cfg_idx, b.cfg_idx) {
                (Some(ia), Some(ib)) => ia.cmp(&ib),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a
                    .phone
                    .name
                    .to_ascii_lowercase()
                    .cmp(&b.phone.name.to_ascii_lowercase())
                    .then_with(|| a.phone.id.cmp(&b.phone.id)),
            })
    });

    entries.into_iter().map(|e| e.phone).collect()
}

/// Resolves a user/CLI query to a single phone by exact unique identifier
/// (`id`, `serial`, or `hardware_serial`), exact name (rejecting duplicates),
/// or unique substring match.
pub fn pick_phone<'a>(phones: &'a [Phone], query: &str) -> Result<&'a Phone, String> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Err("no phone named".into());
    }
    if let Some(p) = phones.iter().find(|p| {
        p.id.eq_ignore_ascii_case(&q)
            || p.serial.eq_ignore_ascii_case(&q)
            || p.hardware_serial
                .as_deref()
                .is_some_and(|hs| hs.eq_ignore_ascii_case(&q))
    }) {
        return Ok(p);
    }
    let exact_names: Vec<&Phone> = phones
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case(&q))
        .collect();
    match exact_names.as_slice() {
        [one] => return Ok(*one),
        many if many.len() > 1 => {
            let ids: Vec<&str> = many.iter().map(|p| p.serial.as_str()).collect();
            return Err(format!("`{query}` matches several: {}", ids.join(", ")));
        }
        _ => {}
    }
    let matches: Vec<&Phone> = phones
        .iter()
        .filter(|p| {
            p.id.to_ascii_lowercase().contains(&q)
                || p.name.to_ascii_lowercase().contains(&q)
                || p.serial.to_ascii_lowercase().contains(&q)
                || p.hardware_serial
                    .as_deref()
                    .is_some_and(|hs| hs.to_ascii_lowercase().contains(&q))
        })
        .collect();
    match matches.as_slice() {
        [one] => Ok(*one),
        [] => Err(format!("no phone matches `{query}`")),
        many => {
            let names: Vec<String> = many
                .iter()
                .map(|p| format!("{} ({})", p.name, p.serial))
                .collect();
            Err(format!("`{query}` matches several: {}", names.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_serial_and_transport() {
        assert_eq!(
            canonical_serial("adb-62250DLCQ000SE-AMMWV0._adb-tls-connect._tcp").as_deref(),
            Some("62250DLCQ000SE")
        );
        assert_eq!(
            canonical_serial("adb-62250DLCQ000SE-AMMWV0 (2)._adb-tls-connect._tcp").as_deref(),
            Some("62250DLCQ000SE")
        );
        assert_eq!(
            canonical_serial("adb-ABC-123-XYZ._adb-tls-connect._tcp").as_deref(),
            Some("ABC-123")
        );
        assert_eq!(
            canonical_serial("ZT422DG9VN").as_deref(),
            Some("ZT422DG9VN")
        );
        assert_eq!(
            canonical_serial("emulator-5554").as_deref(),
            Some("emulator-5554")
        );
        assert_eq!(canonical_serial("192.168.1.237:42855"), None);
        assert_eq!(
            classify_transport("adb-62250DLCQ000SE-AMMWV0 (2)._adb-tls-connect._tcp"),
            PhoneTransport::Wireless
        );
        assert_eq!(
            classify_transport("192.168.1.237:42855"),
            PhoneTransport::Wireless
        );
        assert_eq!(classify_transport("ZT422DG9VN"), PhoneTransport::Usb);
        assert_eq!(
            classify_transport("emulator-5554"),
            PhoneTransport::Emulator
        );
        assert_eq!(endpoint_host("192.168.1.237:42855"), "192.168.1.237");
        assert_eq!(endpoint_host("[fe80::1]:5555"), "fe80::1");
    }

    #[test]
    fn parses_adb_devices_and_mdns_including_conflict_spaces() {
        let out = "\
* daemon not running; starting now at tcp:5037
List of devices attached
adb-62250DLCQ000SE-AMMWV0 (2)._adb-tls-connect._tcp device product:mustang model:Pixel_10_Pro_XL device:mustang transport_id:1
ZT422DG9VN             unauthorized usb:1-2 transport_id:2
R5GL554KHWF            offline
BADUSB1                no permissions (user in plugdev group) usb:1-3 transport_id:4
";
        let devs = parse_adb_devices(out);
        assert_eq!(devs.len(), 4);
        assert_eq!(
            devs[0].serial,
            "adb-62250DLCQ000SE-AMMWV0 (2)._adb-tls-connect._tcp"
        );
        assert_eq!(devs[0].state, PhoneState::Ready);
        assert_eq!(devs[0].model.as_deref(), Some("Pixel 10 Pro XL"));
        assert_eq!(devs[1].state, PhoneState::Unauthorized);
        assert_eq!(devs[2].state, PhoneState::Offline);
        assert_eq!(devs[3].serial, "BADUSB1");
        assert_eq!(devs[3].state, PhoneState::Unauthorized);

        let mdns = "\
List of discovered mdns services
adb-62250DLCQ000SE-AMMWV0 (2)\t_adb-tls-connect._tcp\t192.168.1.237:42855
other-svc\t_http._tcp\t192.168.1.5:8080
";
        let svcs = parse_mdns_services(mdns);
        assert_eq!(svcs.len(), 1);
        assert_eq!(svcs[0].instance, "adb-62250DLCQ000SE-AMMWV0 (2)");
        assert_eq!(svcs[0].endpoint, "192.168.1.237:42855");
    }

    #[test]
    fn parses_device_probe_battery_and_screen() {
        let out = format!(
            "Pixel 10 Pro XL\n{d}\n17\n{d}\n37\n{d}\n62250DLCQ000SE\n{d}\n\
             Current Battery Service state:\n  AC powered: false\n  USB powered: false\n\
               status: 3\n  level: 85\n  scale: 100\n{d}\n  mWakefulness=Awake\n{d}\n      showing=false\n      screenState=SCREEN_STATE_ON\n",
            d = PROBE_DELIM
        );
        let p = parse_device_probe(&out);
        assert_eq!(p.model.as_deref(), Some("Pixel 10 Pro XL"));
        assert_eq!(p.android_version.as_deref(), Some("17"));
        assert_eq!(p.api_level, Some(37));
        assert_eq!(p.serialno.as_deref(), Some("62250DLCQ000SE"));
        assert_eq!(p.battery_percent, Some(85));
        assert_eq!(p.charging, Some(false));
        assert_eq!(p.screen, Some(ScreenState::AwakeUnlocked));

        let locked = format!(
            "Moto G\n{d}\n16\n{d}\n36\n{d}\nZT422DG9VN\n{d}\n  USB powered: true\n  status: 2\n  level: 40\n  scale: 50\n{d}\n  mWakefulness=Awake\n{d}\n  showing=true\n",
            d = PROBE_DELIM
        );
        let pl = parse_device_probe(&locked);
        assert_eq!(pl.battery_percent, Some(80));
        assert_eq!(pl.charging, Some(true));
        assert_eq!(pl.screen, Some(ScreenState::AwakeLocked));

        let asleep = format!(
            "A16\n{d}\n16\n{d}\n36\n{d}\nR5GL554KHWF\n{d}\n  status: 3\n  level: 50\n{d}\n  mWakefulness=Dozing\n{d}\n  showing=true\n  screenState=SCREEN_STATE_OFF\n",
            d = PROBE_DELIM
        );
        assert_eq!(
            parse_device_probe(&asleep).screen,
            Some(ScreenState::Asleep)
        );
    }

    #[test]
    fn folds_usb_and_mdns_and_keeps_missing_wireless_hint() {
        let configured = vec![
            PhoneConfig {
                name: "Pixel 10 Pro XL".into(),
                serial: Some("62250DLCQ000SE".into()),
                address: None,
                wireless: true,
            },
            PhoneConfig {
                name: "Moto G 2026".into(),
                serial: Some("ZT422DG9VN".into()),
                address: None,
                wireless: false,
            },
            PhoneConfig {
                name: "Tablet".into(),
                serial: None,
                address: Some("192.168.1.99".into()),
                wireless: true,
            },
        ];
        let raw = vec![
            RawAdbDevice {
                serial: "adb-62250DLCQ000SE-AMMWV0._adb-tls-connect._tcp".into(),
                state: PhoneState::Ready,
                model: Some("Pixel 10 Pro XL".into()),
                ..Default::default()
            },
            RawAdbDevice {
                serial: "62250DLCQ000SE".into(),
                state: PhoneState::Ready,
                model: Some("Pixel 10 Pro XL".into()),
                ..Default::default()
            },
            RawAdbDevice {
                serial: "ZT422DG9VN".into(),
                state: PhoneState::Unauthorized,
                model: Some("Moto G 2026".into()),
                ..Default::default()
            },
        ];
        let mdns = vec![MdnsService {
            instance: "adb-62250DLCQ000SE-AMMWV0".into(),
            reg_type: "_adb-tls-connect._tcp".into(),
            endpoint: "192.168.1.237:42855".into(),
        }];
        let mut probes = BTreeMap::new();
        probes.insert(
            "62250DLCQ000SE".into(),
            DeviceProbe {
                model: Some("Pixel 10 Pro XL".into()),
                android_version: Some("17".into()),
                api_level: Some(37),
                serialno: Some("62250DLCQ000SE".into()),
                battery_percent: Some(85),
                charging: Some(false),
                screen: Some(ScreenState::AwakeUnlocked),
            },
        );
        let mut known = BTreeMap::new();
        let merged = merge_phones(
            &configured,
            &raw,
            &mdns,
            &probes,
            &BTreeMap::new(),
            &[],
            &mut known,
            100,
        );
        assert_eq!(merged.len(), 3);
        let p = &merged[0];
        assert_eq!(p.name, "Pixel 10 Pro XL");
        assert_eq!(p.transport, PhoneTransport::Usb);
        assert_eq!(p.serial, "62250DLCQ000SE");
        assert_eq!(p.endpoint.as_deref(), Some("192.168.1.237:42855"));
        assert_eq!(p.battery_percent, Some(85));
        assert!(p.action_needed.is_none());

        assert_eq!(merged[1].name, "Moto G 2026");
        assert_eq!(merged[1].state, PhoneState::Unauthorized);
        assert!(
            merged[1]
                .action_needed
                .as_deref()
                .unwrap()
                .contains("USB debugging")
        );

        assert_eq!(merged[2].name, "Tablet");
        assert_eq!(merged[2].state, PhoneState::Missing);
        assert!(merged[2].wireless_hint);
        assert!(merged[2].action_needed.as_deref().unwrap().contains("VPN"));

        let again = merge_phones(
            &configured,
            &raw,
            &mdns,
            &probes,
            &BTreeMap::new(),
            &merged,
            &mut known,
            500,
        );
        assert_eq!(again[0].since, 100);
        assert_eq!(
            pick_phone(&merged, "pixel").unwrap().name,
            "Pixel 10 Pro XL"
        );
        assert_eq!(
            pick_phone(&merged, "ZT422DG9VN").unwrap().name,
            "Moto G 2026"
        );
        assert!(pick_phone(&merged, "nope").is_err());
    }

    #[test]
    fn keeps_two_emulators_with_shared_ro_serialno_distinct() {
        let raw = vec![
            RawAdbDevice {
                serial: "emulator-5554".into(),
                state: PhoneState::Ready,
                ..Default::default()
            },
            RawAdbDevice {
                serial: "emulator-5556".into(),
                state: PhoneState::Ready,
                ..Default::default()
            },
        ];
        let mut probes = BTreeMap::new();
        for s in ["emulator-5554", "emulator-5556"] {
            probes.insert(
                s.into(),
                DeviceProbe {
                    serialno: Some("EMULATOR36X1X2X0".into()),
                    ..Default::default()
                },
            );
        }
        let mut known = BTreeMap::new();
        let merged = merge_phones(
            &[],
            &raw,
            &[],
            &probes,
            &BTreeMap::new(),
            &[],
            &mut known,
            1,
        );
        assert_eq!(merged.len(), 2);
        assert_ne!(merged[0].id, merged[1].id);
        assert_eq!(merged[0].id, "phone:emulator-5554");
        assert_eq!(merged[1].id, "phone:emulator-5556");
    }

    #[test]
    fn preserves_tcp_id_on_probe_timeout_and_folds_address_only_config() {
        let cfg = vec![PhoneConfig {
            name: "Lab Pixel".into(),
            serial: None,
            address: Some("192.168.1.200".into()),
            wireless: true,
        }];
        let raw_tcp = vec![RawAdbDevice {
            serial: "192.168.1.200:5555".into(),
            state: PhoneState::Ready,
            ..Default::default()
        }];
        let mut probes = BTreeMap::new();
        probes.insert(
            "192.168.1.200:5555".into(),
            DeviceProbe {
                serialno: Some("REALSER123".into()),
                ..Default::default()
            },
        );
        // Unconfigured TCP phone keeps its phone:<hw_serial> id when next probe times out.
        let mut known = BTreeMap::new();
        let first = merge_phones(
            &[],
            &raw_tcp,
            &[],
            &probes,
            &BTreeMap::new(),
            &[],
            &mut known,
            1,
        );
        assert_eq!(first[0].id, "phone:realser123");
        let second = merge_phones(
            &[],
            &raw_tcp,
            &[],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &first,
            &mut known,
            2,
        );
        assert_eq!(second[0].id, "phone:realser123");

        // Address-only [[phone]] on both USB and Wi-Fi folds into a single entry.
        let both = vec![
            RawAdbDevice {
                serial: "REALSER123".into(),
                state: PhoneState::Ready,
                ..Default::default()
            },
            RawAdbDevice {
                serial: "192.168.1.200:5555".into(),
                state: PhoneState::Ready,
                ..Default::default()
            },
        ];
        let mut known_folded = BTreeMap::new();
        let folded = merge_phones(
            &cfg,
            &both,
            &[],
            &probes,
            &BTreeMap::new(),
            &[],
            &mut known_folded,
            3,
        );
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].name, "Lab Pixel");
        assert_eq!(folded[0].transport, PhoneTransport::Usb);
        assert_eq!(folded[0].endpoint.as_deref(), Some("192.168.1.200:5555"));
    }

    #[test]
    fn keeps_folded_tcp_alias_across_usb_win_and_offline_or_timeout() {
        let mut known = BTreeMap::new();
        let tcp_ready = vec![RawAdbDevice {
            serial: "192.168.1.5:5555".into(),
            state: PhoneState::Ready,
            ..Default::default()
        }];
        let mut tcp_probe = BTreeMap::new();
        tcp_probe.insert(
            "192.168.1.5:5555".into(),
            DeviceProbe {
                serialno: Some("ABC123".into()),
                ..Default::default()
            },
        );
        // Poll 1: TCP only with probe.
        let p1 = merge_phones(
            &[],
            &tcp_ready,
            &[],
            &tcp_probe,
            &BTreeMap::new(),
            &[],
            &mut known,
            1,
        );
        assert_eq!(p1.len(), 1);
        assert_eq!(p1[0].id, "phone:abc123");

        // Poll 2: USB + TCP both ready; USB wins the fold, so p2 only records serial "ABC123".
        let both_ready = vec![
            RawAdbDevice {
                serial: "ABC123".into(),
                state: PhoneState::Ready,
                ..Default::default()
            },
            RawAdbDevice {
                serial: "192.168.1.5:5555".into(),
                state: PhoneState::Ready,
                ..Default::default()
            },
        ];
        let p2 = merge_phones(
            &[],
            &both_ready,
            &[],
            &tcp_probe,
            &BTreeMap::new(),
            &p1,
            &mut known,
            2,
        );
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].serial, "ABC123");
        assert_eq!(p2[0].id, "phone:abc123");

        // Poll 3a: TCP goes offline (no probe); must still fold into phone:abc123.
        let usb_and_offline_tcp = vec![
            RawAdbDevice {
                serial: "ABC123".into(),
                state: PhoneState::Ready,
                ..Default::default()
            },
            RawAdbDevice {
                serial: "192.168.1.5:5555".into(),
                state: PhoneState::Offline,
                ..Default::default()
            },
        ];
        let p3a = merge_phones(
            &[],
            &usb_and_offline_tcp,
            &[],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &p2,
            &mut known,
            3,
        );
        assert_eq!(p3a.len(), 1);
        assert_eq!(p3a[0].id, "phone:abc123");

        // Poll 3b: TCP is ready again, probe times out; must still fold into phone:abc123.
        let p3b = merge_phones(
            &[],
            &both_ready,
            &[],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &p3a,
            &mut known,
            4,
        );
        assert_eq!(p3b.len(), 1);
        assert_eq!(p3b[0].id, "phone:abc123");

        // Poll 4: fresh probe on the same IP reports a different hardware serial (DHCP reuse).
        let mut reused_probe = BTreeMap::new();
        reused_probe.insert(
            "192.168.1.5:5555".into(),
            DeviceProbe {
                serialno: Some("XYZ999".into()),
                ..Default::default()
            },
        );
        let p4 = merge_phones(
            &[],
            &both_ready,
            &[],
            &reused_probe,
            &BTreeMap::new(),
            &p3b,
            &mut known,
            5,
        );
        assert_eq!(p4.len(), 2);
        assert!(p4.iter().any(|p| p.id == "phone:abc123"));
        assert!(p4.iter().any(|p| p.id == "phone:xyz999"));
    }

    #[test]
    fn forgets_absent_tcp_serial_and_prefers_known_over_canonical() {
        // R3: absent address is forgotten after disappearing from adb devices.
        let mut known = BTreeMap::new();
        let tcp_ready = vec![RawAdbDevice {
            serial: "192.168.1.5:5555".into(),
            state: PhoneState::Ready,
            ..Default::default()
        }];
        let mut tcp_probe = BTreeMap::new();
        tcp_probe.insert(
            "192.168.1.5:5555".into(),
            DeviceProbe {
                serialno: Some("AAA".into()),
                ..Default::default()
            },
        );
        let p1 = merge_phones(
            &[],
            &tcp_ready,
            &[],
            &tcp_probe,
            &BTreeMap::new(),
            &[],
            &mut known,
            1,
        );
        assert_eq!(p1[0].id, "phone:aaa");

        let p2 = merge_phones(
            &[],
            &[],
            &[],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &p1,
            &mut known,
            2,
        );
        assert!(p2.is_empty());
        assert!(known.is_empty());

        let p3 = merge_phones(
            &[],
            &tcp_ready,
            &[],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &p2,
            &mut known,
            3,
        );
        assert_eq!(p3[0].id, "phone:192.168.1.5:5555");

        // R4: probed ro.serialno wins over canonical USB serial across probe timeouts.
        let mut usb_known = BTreeMap::new();
        let usb_ready = vec![RawAdbDevice {
            serial: "USBSER".into(),
            state: PhoneState::Ready,
            ..Default::default()
        }];
        let mut usb_probe = BTreeMap::new();
        usb_probe.insert(
            "USBSER".into(),
            DeviceProbe {
                serialno: Some("ROSER".into()),
                ..Default::default()
            },
        );
        let u1 = merge_phones(
            &[],
            &usb_ready,
            &[],
            &usb_probe,
            &BTreeMap::new(),
            &[],
            &mut usb_known,
            1,
        );
        assert_eq!(u1[0].id, "phone:roser");
        let u2 = merge_phones(
            &[],
            &usb_ready,
            &[],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &u1,
            &mut usb_known,
            2,
        );
        assert_eq!(u2[0].id, "phone:roser");
    }

    #[test]
    fn dhcp_reuse_does_not_misattribute_conflicting_serial() {
        let cfg = vec![PhoneConfig {
            name: "Phone A".into(),
            serial: Some("AAA111".into()),
            address: Some("192.168.1.50".into()),
            wireless: true,
        }];
        let raw = vec![RawAdbDevice {
            serial: "192.168.1.50:5555".into(),
            state: PhoneState::Ready,
            ..Default::default()
        }];
        let mut probes = BTreeMap::new();
        probes.insert(
            "192.168.1.50:5555".into(),
            DeviceProbe {
                serialno: Some("BBB222".into()),
                model: Some("Other Phone".into()),
                ..Default::default()
            },
        );
        let mut known = BTreeMap::new();
        let merged = merge_phones(
            &cfg,
            &raw,
            &[],
            &probes,
            &BTreeMap::new(),
            &[],
            &mut known,
            1,
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].hardware_serial.as_deref(), Some("BBB222"));
        assert!(!merged[0].configured);
        assert_eq!(merged[1].name, "Phone A");
        assert_eq!(merged[1].state, PhoneState::Missing);
    }

    #[test]
    fn pick_phone_rejects_duplicate_exact_names() {
        let phones = vec![
            Phone {
                id: "phone:s1".into(),
                name: "Moto G".into(),
                serial: "S1".into(),
                ..Default::default()
            },
            Phone {
                id: "phone:s2".into(),
                name: "Moto G".into(),
                serial: "S2".into(),
                ..Default::default()
            },
        ];
        assert!(
            pick_phone(&phones, "Moto G")
                .unwrap_err()
                .contains("several")
        );
        assert_eq!(pick_phone(&phones, "S2").unwrap().id, "phone:s2");
    }

    #[test]
    fn parses_proc_tcp_listen_inodes() {
        let sample = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
  18: 0100007F:13AD 00000000:0000 0A 00000000:00000000 00:00000000 00:00000000  1000        0 33510935 1 0 100 0 0 10 0
  57: 0100007F:13AD 0100007F:97B9 06 00000000:00000000 03:0000172C 00000000     0        0 0 3 0
";
        assert_eq!(parse_proc_tcp_listen_inodes(sample, 5037), vec![33510935]);
        assert!(parse_proc_tcp_listen_inodes(sample, 8080).is_empty());
    }
}
