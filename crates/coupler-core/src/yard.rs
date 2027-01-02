//! The yard: every source's view of the desk merged into one list of
//! devices. Sources (BlueZ, UPower, the headset's base station, the key
//! lights) report into it; [`Yard::refresh`] says which devices changed.
//! No I/O here, so every rule about what a device is has a test.
//!
//! - A Bluetooth device shows while it is paired or connected. Its battery
//!   comes from UPower when UPower knows it (UPower files a Bluetooth device
//!   under its address as the serial, and says when it charges), else from
//!   BlueZ's Battery1.
//! - A UPower battery that no Bluetooth device claims shows on its own (a
//!   receiver dongle, a USB controller), and stays, disconnected, once
//!   UPower drops it.
//! - The headset shows once its base station has been seen, and is
//!   connected while the base says it is linked.
//! - Each configured key light shows, connected while it answers.
//! - A device that disconnects keeps its place but loses its battery: a
//!   percent nobody can read is not shown as if it were current.

use crate::config::{Config, LightConfig};
use crate::forecast::Drain;
use crate::headset::{Reading, Tuning};
use crate::model::{
    AdapterHealth, AdapterState, Confirm, Device, Drift, Kind, Level, LightState, Lights, LinkRole,
    LinkTransport, Nearby, PairError, PairStage, Pairing, PinPrompt, PresetInfo, SceneInfo,
    SceneStepResult, Snapshot, Via,
};
use crate::sources::{BtDevice, Props, UpDevice};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Default)]
struct HeadsetSource {
    name: String,
    /// The base station is plugged in.
    present: bool,
    reading: Option<Reading>,
}

/// What changed for one device in a [`Yard::refresh`].
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub device: Device,
    /// It connected or disconnected (or appeared).
    pub connection: bool,
    /// Its battery or charging changed.
    pub battery: bool,
    /// The first time this run sees it: not a connect or disconnect.
    pub first: bool,
    /// It left the list: forgotten, or gone from the config.
    pub removed: bool,
}

#[derive(Debug, Default)]
pub struct Yard {
    /// By object path: with two adapters one address can be known twice, and
    /// [`Yard::bt_at`] picks the one that counts.
    bt: BTreeMap<String, BtDevice>,
    /// Each BlueZ adapter by object path, and whether it is powered.
    adapters: BTreeMap<String, bool>,
    /// Addresses BlueZ no longer knows. UPower drops a forgotten device's
    /// battery a moment later; until then it is not a device of its own.
    forgotten: HashSet<String>,
    /// By object path.
    up: BTreeMap<String, UpDevice>,
    headset: Option<HeadsetSource>,
    /// The sidetone and EQ preset Coupler last set on it.
    tuning: Tuning,
    /// `headsetcontrol` is there to set them with.
    can_tune: bool,
    /// Latest reading for the configured Switchyard peer (for example a Steam Deck).
    deck: Option<crate::deck::DeckReading>,
    lights: Vec<(LightConfig, Option<LightState>)>,
    cfg: Config,
    bluetooth: Option<bool>,
    /// The adapter in use: the first powered one, else the first.
    adapter: Option<String>,
    /// Devices as of the last refresh, by id, in order.
    last: Vec<Device>,
    /// UPower-only devices seen this run, kept when UPower drops them.
    ghosts: BTreeMap<String, Device>,
    since: HashMap<String, u64>,
    /// Each device's drain, fit from the history.
    drains: HashMap<String, Drain>,
    /// The next call on the calendar.
    call: Option<crate::calls::Call>,
    /// When the last refresh ran.
    now: u64,
    /// The preset Coupler last set, to catch lights changed outside it.
    applied: Option<String>,
    /// Devices whose battery is wearing: how much faster they drain.
    wear: HashMap<String, u16>,
    /// Discovery, pairing and its agent's questions.
    pairing: Pairing,
    /// Live HCI link metadata keyed by uppercase MAC.
    hci_links: HashMap<String, (LinkTransport, LinkRole)>,
    /// Adapter/controller health from BlueZ + sysfs.
    adapter_health: Option<AdapterHealth>,
    /// Last stable nearby order for 2s RSSI hysteresis.
    nearby_order: Vec<String>,
    nearby_sorted_at: u64,
    /// Removable volumes from UDisks2.
    volumes: Vec<crate::drives::Volume>,
    /// True when the session lock guard reports locked.
    session_locked: bool,
    /// Active LUKS unlock prompt for the drawer overlay.
    unlock_prompt: Option<crate::drives::UnlockPrompt>,
    /// Corsair MM700 RGB doorway mousepad state.
    mat: crate::mm700::MatState,
    /// Elgato Cam Link 4K / V4L2 camera state.
    camera: crate::camera::CameraState,
    /// Name of the last activated desk scene.
    active_scene: Option<String>,
    /// Per-step outcomes of the last scene run.
    scene_results: Vec<SceneStepResult>,
    /// Currently active follow triggers (`logbook.*`, `layover.*`, `broker.asking`).
    active_triggers: Vec<String>,
    /// Android phone reachability, adb server status, and active leases.
    phones: crate::phones::PhonesState,
    /// Exclusive multi-agent leases keyed by `Phone::id`.
    phone_leases: BTreeMap<String, crate::phones::PhoneLease>,
    /// Previous `Phone::id` values for migrated active leases so callers
    /// holding an older id (such as `LeaseGuard`) can still release them.
    phone_lease_aliases: BTreeMap<String, Vec<String>>,
    /// Monotonic counter for unique phone lease tokens.
    next_lease_token: u64,
}

impl Yard {
    pub fn new(cfg: Config) -> Yard {
        let mut y = Yard::default();
        y.set_config(cfg);
        y
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// A new config: the light list follows it, keeping what is known about
    /// lights that stay.
    pub fn set_config(&mut self, cfg: Config) {
        if !cfg.deck.enabled || cfg.deck.peer != self.cfg.deck.peer {
            self.deck = None;
        }
        let old = std::mem::take(&mut self.lights);
        self.lights = cfg
            .light
            .iter()
            .map(|l| {
                let known = old
                    .iter()
                    .find(|(o, _)| o.name == l.name && o.address == l.address)
                    .and_then(|(_, s)| *s);
                (l.clone(), known)
            })
            .collect();
        self.cfg = cfg;
    }

    // ---- BlueZ

    /// Everything BlueZ has, after a (re)start.
    pub fn bluez_reset(&mut self, devices: Vec<BtDevice>, adapters: Vec<(String, bool)>) {
        let before: Vec<String> = self.bt.values().map(|d| d.address.clone()).collect();
        self.bt = devices.into_iter().map(|d| (d.path.clone(), d)).collect();
        for a in before {
            self.note_forgotten(a);
        }
        self.adapters = adapters.into_iter().collect();
        self.adapter = None;
        self.adapters_changed();
    }

    /// Bluetooth is on while any adapter is, and the adapter in use stays
    /// until another is powered and it is not.
    fn adapters_changed(&mut self) {
        self.bluetooth = (!self.adapters.is_empty()).then(|| self.adapters.values().any(|on| *on));
        let in_use = self.adapter.as_ref().and_then(|a| self.adapters.get(a));
        if in_use != Some(&true) {
            let powered = self.adapters.iter().find(|(_, on)| **on);
            if let Some((path, _)) = powered.or_else(|| {
                // Nothing powered: keep the one in use, if it is still there.
                self.adapters.iter().next().filter(|_| in_use.is_none())
            }) {
                self.adapter = Some(path.clone());
            } else if in_use.is_none() {
                self.adapter = None;
            }
        }
    }

    /// Remembers an address BlueZ dropped, unless another adapter has it.
    fn note_forgotten(&mut self, address: String) {
        if !self.bt.values().any(|d| d.address == address) {
            self.forgotten.insert(address);
        }
    }

    /// The device at `address`, on whichever adapter has the better claim.
    fn bt_at(&self, address: &str) -> Option<&BtDevice> {
        self.bt
            .values()
            .filter(|d| d.address.eq_ignore_ascii_case(address))
            .max_by_key(|d| claim(d))
    }

    /// BlueZ went away.
    pub fn bluez_gone(&mut self) {
        for d in self.bt.values_mut() {
            d.connected = false;
            d.battery = None;
        }
        self.bluetooth = None;
        self.adapters.clear();
        self.adapter = None;
    }

    pub fn bluez_device(&mut self, d: BtDevice) {
        self.forgotten.remove(&d.address);
        self.bt.insert(d.path.clone(), d);
    }

    pub fn bluez_changed(&mut self, path: &str, changed: &Props) {
        if let Some(d) = self.bt.get_mut(path) {
            d.update(changed);
            if !d.connected {
                d.battery = None;
            }
        }
    }

    pub fn bluez_invalidated(&mut self, path: &str, invalidated: &[String]) {
        if let Some(d) = self.bt.get_mut(path) {
            d.invalidate(invalidated);
        }
    }

    pub fn bluez_battery(&mut self, path: &str, percent: Option<u8>) {
        if let Some(d) = self.bt.get_mut(path) {
            d.battery = percent;
        }
    }

    /// The device was removed (forgotten, or it was never paired and went).
    pub fn bluez_removed(&mut self, path: &str) {
        if let Some(d) = self.bt.remove(path) {
            self.note_forgotten(d.address);
        }
    }

    /// An adapter appeared, or was switched on or off.
    pub fn adapter_powered(&mut self, path: &str, on: bool) {
        self.adapters.insert(path.to_string(), on);
        self.adapters_changed();
    }

    pub fn set_adapter(&mut self, path: Option<String>) {
        self.adapter = path;
    }

    pub fn adapter(&self) -> Option<&str> {
        self.adapter.as_deref()
    }

    pub fn bt_path(&self, address: &str) -> Option<&str> {
        self.bt_at(address).map(|d| d.path.as_str())
    }

    // ---- UPower

    pub fn upower_reset(&mut self, devices: Vec<UpDevice>) {
        self.up = devices.into_iter().map(|d| (d.path.clone(), d)).collect();
        self.forgotten.clear();
    }

    pub fn upower_device(&mut self, d: UpDevice) {
        // A battery that appears after its device was forgotten is a new
        // connection (a controller on its cable).
        if let Some(a) = d.bt_address() {
            self.forgotten.remove(&a);
        }
        self.up.insert(d.path.clone(), d);
    }

    pub fn upower_changed(&mut self, path: &str, changed: &Props) {
        if let Some(d) = self.up.get_mut(path) {
            d.update(changed);
        }
    }

    pub fn upower_removed(&mut self, path: &str) {
        if let Some(a) = self.up.remove(path).and_then(|d| d.bt_address()) {
            self.forgotten.remove(&a);
        }
    }

    // ---- the headset

    /// The base station was plugged in (`Some(name)`) or unplugged.
    pub fn base_station(&mut self, name: Option<&str>) {
        match name {
            Some(n) => {
                let h = self.headset.get_or_insert_with(HeadsetSource::default);
                h.name = n.to_string();
                h.present = true;
            }
            None => {
                if let Some(h) = &mut self.headset {
                    h.present = false;
                    h.reading = None;
                }
            }
        }
    }

    pub fn headset(&mut self, r: Reading) {
        if let Some(h) = &mut self.headset {
            h.reading = Some(r);
        }
    }

    /// The base station stopped answering: its last reading is no longer
    /// known to be true.
    pub fn headset_silent(&mut self) {
        if let Some(h) = &mut self.headset {
            h.reading = None;
        }
    }

    /// The headset's name and whether it is on and linked, once its base
    /// station is plugged in.
    pub fn headset_link(&self) -> Option<(&str, bool)> {
        let h = self.headset.as_ref().filter(|h| h.present)?;
        Some((&h.name, h.reading.is_some_and(|r| r.linked)))
    }

    pub fn tuning(&self) -> Tuning {
        self.tuning
    }

    pub fn set_tuning(&mut self, t: Tuning) {
        self.tuning = t;
    }

    pub fn set_can_tune(&mut self, yes: bool) {
        self.can_tune = yes;
    }

    // ---- Steam Deck (Switchyard peer)

    pub fn set_deck(&mut self, reading: Option<crate::deck::DeckReading>) {
        self.deck = reading;
    }

    // ---- the lights

    pub fn light(&mut self, name: &str, state: Option<LightState>) {
        if let Some((_, s)) = self.lights.iter_mut().find(|(l, _)| l.name == name) {
            *s = state;
        }
    }

    /// Coupler set the lights to this preset.
    pub fn set_applied(&mut self, preset: Option<String>) {
        self.applied = preset;
    }

    pub fn light_states(&self) -> Vec<(String, Option<LightState>)> {
        self.lights
            .iter()
            .map(|(l, s)| (l.name.clone(), *s))
            .collect()
    }

    // ---- the forecast

    /// A device's drain, fit from the history (`None`: not enough yet).
    pub fn set_drain(&mut self, id: &str, drain: Option<Drain>) {
        match drain {
            Some(d) => self.drains.insert(id.to_string(), d),
            None => self.drains.remove(id),
        };
    }

    // ---- hardware diagnostics

    pub fn set_hci_links(&mut self, links: HashMap<String, (LinkTransport, LinkRole)>) {
        self.hci_links = links;
    }

    pub fn set_adapter_health(&mut self, health: Option<AdapterHealth>) {
        self.adapter_health = health;
    }

    pub fn adapter_health(&self) -> Option<&AdapterHealth> {
        self.adapter_health.as_ref()
    }

    // ---- removable drives

    /// Replaces the current removable-volume list, returning true if it changed.
    pub fn set_volumes(&mut self, volumes: Vec<crate::drives::Volume>) -> bool {
        if self.volumes == volumes {
            return false;
        }
        self.volumes = volumes;
        true
    }

    pub fn volumes(&self) -> &[crate::drives::Volume] {
        &self.volumes
    }

    pub fn volume(&self, id: &str) -> Option<&crate::drives::Volume> {
        self.volumes
            .iter()
            .find(|v| v.id == id || v.object_path == id)
    }

    pub fn set_session_locked(&mut self, locked: bool) -> bool {
        if self.session_locked == locked {
            return false;
        }
        self.session_locked = locked;
        true
    }

    pub fn session_locked(&self) -> bool {
        self.session_locked
    }

    pub fn set_unlock_prompt(&mut self, prompt: Option<crate::drives::UnlockPrompt>) -> bool {
        if self.unlock_prompt == prompt {
            return false;
        }
        self.unlock_prompt = prompt;
        true
    }

    pub fn unlock_prompt(&self) -> Option<&crate::drives::UnlockPrompt> {
        self.unlock_prompt.as_ref()
    }

    // ---- doorway mat, camera, scenes, triggers

    pub fn set_mat(&mut self, mat: crate::mm700::MatState) -> bool {
        if self.mat == mat {
            return false;
        }
        self.mat = mat;
        true
    }

    pub fn mat(&self) -> &crate::mm700::MatState {
        &self.mat
    }

    pub fn set_camera(&mut self, mut camera: crate::camera::CameraState) -> bool {
        camera.presets = self.cfg.camera_preset.iter().map(|p| p.info()).collect();
        camera.active_preset = crate::camera::matching_preset(&camera.presets, &camera.controls);
        if self.camera == camera {
            return false;
        }
        self.camera = camera;
        true
    }

    pub fn camera(&self) -> &crate::camera::CameraState {
        &self.camera
    }

    pub fn set_active_scene(&mut self, name: Option<String>, results: Vec<SceneStepResult>) {
        self.active_scene = name;
        self.scene_results = results;
    }

    pub fn active_scene(&self) -> Option<&str> {
        self.active_scene.as_deref()
    }

    pub fn scene_results(&self) -> &[SceneStepResult] {
        &self.scene_results
    }

    pub fn set_active_triggers(&mut self, triggers: Vec<String>) -> bool {
        if self.active_triggers == triggers {
            return false;
        }
        self.active_triggers = triggers;
        true
    }

    pub fn active_triggers(&self) -> &[String] {
        &self.active_triggers
    }

    // ---- Android phones & leases

    pub fn phones(&self) -> &crate::phones::PhonesState {
        &self.phones
    }

    pub fn phone_leases(&self) -> &BTreeMap<String, crate::phones::PhoneLease> {
        &self.phone_leases
    }

    fn sync_phone_leases(&mut self) {
        for p in &mut self.phones.phones {
            p.locked_by = self.phone_leases.get(&p.id).cloned();
        }
    }

    fn phone_has_serial(p: &crate::phones::Phone, s: &str) -> bool {
        !s.is_empty()
            && (p.serial.eq_ignore_ascii_case(s)
                || p.endpoint
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(s))
                || p.folded_serials.iter().any(|f| f.eq_ignore_ascii_case(s)))
    }

    fn lease_conflicts_with_phone(
        lease: &crate::phones::PhoneLease,
        phone: &crate::phones::Phone,
    ) -> bool {
        match (&lease.hardware_serial, &phone.hardware_serial) {
            (Some(lh), Some(ph)) => lh.eq_ignore_ascii_case(ph),
            (None, _) | (_, None) => Self::phone_has_serial(phone, &lease.phone_serial),
        }
    }

    /// Stores a refreshed [`PhonesState`], migrating leases when a phone's id
    /// changes safely (using the lease's own `hardware_serial`, or its
    /// `phone_serial` before identity is known) and re-applying active leases
    /// so background probes never wipe a lease claimed mid-poll.
    pub fn set_phones(&mut self, mut state: crate::phones::PhonesState) -> bool {
        let migrations: Vec<(String, String)> = self
            .phone_leases
            .iter()
            .filter(|(old_id, _)| {
                !state
                    .phones
                    .iter()
                    .any(|p| p.id == **old_id && p.state != crate::phones::PhoneState::Missing)
            })
            .filter_map(|(old_id, lease)| {
                let mut candidates = state.phones.iter().filter(|new| {
                    if new.id == *old_id || new.state == crate::phones::PhoneState::Missing {
                        return false;
                    }
                    match (&lease.hardware_serial, &new.hardware_serial) {
                        (Some(lh), Some(nh)) => lh.eq_ignore_ascii_case(nh),
                        (None, _) => Self::phone_has_serial(new, &lease.phone_serial),
                        (Some(_), None) => false,
                    }
                });
                let only = candidates.next()?;
                if candidates.next().is_some() || self.phone_leases.contains_key(&only.id) {
                    return None;
                }
                Some((old_id.clone(), only.id.clone()))
            })
            .collect();
        for (old_id, new_id) in migrations {
            if self.phone_leases.contains_key(&new_id) {
                continue;
            }
            if let Some(lease) = self.phone_leases.remove(&old_id) {
                let mut aliases = self.phone_lease_aliases.remove(&old_id).unwrap_or_default();
                aliases.push(old_id);
                let mut deduped: Vec<String> = Vec::new();
                for a in aliases {
                    if !a.eq_ignore_ascii_case(&new_id)
                        && !deduped.iter().any(|d| d.eq_ignore_ascii_case(&a))
                    {
                        deduped.push(a);
                    }
                }
                if !deduped.is_empty() {
                    let entry = self.phone_lease_aliases.entry(new_id.clone()).or_default();
                    for a in deduped {
                        if !entry.iter().any(|d| d.eq_ignore_ascii_case(&a)) {
                            entry.push(a);
                        }
                    }
                    entry.retain(|d| !d.eq_ignore_ascii_case(&new_id));
                }
                self.phone_leases.insert(new_id, lease);
            }
        }
        for p in &mut state.phones {
            if let Some(lease) = self.phone_leases.get_mut(&p.id) {
                if p.state != crate::phones::PhoneState::Missing {
                    lease.phone_name = p.name.clone();
                    if !p.serial.is_empty() {
                        lease.phone_serial = p.serial.clone();
                    }
                    if lease.hardware_serial.is_none() && p.hardware_serial.is_some() {
                        lease.hardware_serial = p.hardware_serial.clone();
                    }
                }
                p.locked_by = Some(lease.clone());
            } else {
                p.locked_by = None;
            }
        }
        if self.phones == state {
            return false;
        }
        self.phones = state;
        true
    }

    /// Drops leases whose TTL expired or whose holder PID exited (or was reused).
    pub fn reap_phone_leases(
        &mut self,
        now: u64,
        mut pid_alive: impl FnMut(u32, Option<u64>) -> bool,
    ) -> bool {
        let before = self.phone_leases.len();
        self.phone_leases.retain(|_, lease| {
            let expired = lease.expires_ms.is_some_and(|e| e <= now);
            let dead = lease
                .pid
                .is_some_and(|p| !pid_alive(p, lease.pid_start_ticks));
            !expired && !dead
        });
        self.phone_lease_aliases
            .retain(|k, _| self.phone_leases.contains_key(k));
        if self.phone_leases.len() == before {
            return false;
        }
        self.sync_phone_leases();
        true
    }

    /// Acquires (or renews/borrows for the same holder) an exclusive lease.
    /// Returns `(phone, created)` where `created` is `true` only when a new
    /// lease was inserted.
    #[allow(clippy::too_many_arguments)]
    pub fn claim_phone(
        &mut self,
        target: &str,
        holder: &str,
        pid: Option<u32>,
        pid_start_ticks: Option<u64>,
        ttl_secs: Option<u64>,
        now: u64,
        pid_alive: impl FnMut(u32, Option<u64>) -> bool,
    ) -> Result<(crate::phones::Phone, bool), String> {
        let clean_holder = crate::sources::clean(holder.trim());
        if clean_holder.is_empty() {
            return Err("holder name cannot be empty".into());
        }
        self.reap_phone_leases(now, pid_alive);
        let mut picked = crate::phones::pick_phone(&self.phones.phones, target)?.clone();
        if picked.state == crate::phones::PhoneState::Missing
            && !self.phone_leases.contains_key(&picked.id)
            && let Some((aliased_id, _)) = self
                .phone_lease_aliases
                .iter()
                .find(|(_, al)| al.iter().any(|a| a.eq_ignore_ascii_case(&picked.id)))
        {
            if let Some(p) = self.phones.phones.iter().find(|p| p.id == *aliased_id) {
                picked = p.clone();
            } else if let Some(other) = self.phone_leases.get(aliased_id) {
                let age_secs = now.saturating_sub(other.since_ms) / 1000;
                let pid_str = other.pid.map(|p| format!(" (pid {p})")).unwrap_or_default();
                return Err(format!(
                    "phone `{}` is already held as `{aliased_id}` by `{}`{pid_str} for {age_secs}s",
                    picked.id, other.holder
                ));
            }
        }
        let (id, phone_name, phone_serial) = (
            picked.id.clone(),
            picked.name.clone(),
            picked.serial.clone(),
        );
        let incoming_expires = ttl_secs.map(|s| now.saturating_add(s.saturating_mul(1000)));
        let created = if let Some(cur) = self.phone_leases.get_mut(&id) {
            if cur.holder == clean_holder && cur.pid == pid {
                cur.expires_ms = incoming_expires;
                cur.pid_start_ticks = pid_start_ticks.or(cur.pid_start_ticks);
                if cur.hardware_serial.is_none() {
                    cur.hardware_serial = picked.hardware_serial.clone();
                }
                false
            } else if cur.holder == clean_holder && cur.pid.is_none() && pid.is_some() {
                // Allow `phone run --holder X` to run under a manual `phone claim --holder X`
                // without overwriting its PID, token, or existing TTL.
                cur.expires_ms = match (cur.expires_ms, incoming_expires) {
                    (existing, None) => existing,
                    (None, Some(_)) => None,
                    (Some(a), Some(b)) => Some(a.max(b)),
                };
                false
            } else {
                let age_secs = now.saturating_sub(cur.since_ms) / 1000;
                let pid_str = cur.pid.map(|p| format!(" (pid {p})")).unwrap_or_default();
                return Err(format!(
                    "phone `{id}` is held by `{}`{pid_str} for {age_secs}s",
                    cur.holder
                ));
            }
        } else {
            if let Some((other_id, other)) = self.phone_leases.iter().find(|(other_id, other)| {
                *other_id != &id && Self::lease_conflicts_with_phone(other, &picked)
            }) {
                let age_secs = now.saturating_sub(other.since_ms) / 1000;
                let pid_str = other.pid.map(|p| format!(" (pid {p})")).unwrap_or_default();
                return Err(format!(
                    "phone `{id}` is already held as `{other_id}` by `{}`{pid_str} for {age_secs}s",
                    other.holder
                ));
            }
            self.next_lease_token = self.next_lease_token.max(now).saturating_add(1);
            let lease = crate::phones::PhoneLease {
                holder: clean_holder,
                pid,
                pid_start_ticks,
                token: self.next_lease_token,
                since_ms: now,
                expires_ms: incoming_expires,
                phone_name,
                phone_serial,
                hardware_serial: picked.hardware_serial.clone(),
            };
            self.phone_leases.insert(id.clone(), lease);
            true
        };
        self.sync_phone_leases();
        let phone = self
            .phones
            .phones
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| format!("phone `{id}` disappeared"))?;
        Ok((phone, created))
    }

    fn resolve_release_id(&self, target: &str, token: Option<u64>) -> Result<String, String> {
        if let Some(want_tok) = token
            && let Some((id, _)) = self.phone_leases.iter().find(|(_, l)| l.token == want_tok)
        {
            return Ok(id.clone());
        }
        let q = target.trim().to_ascii_lowercase();
        if !q.is_empty() {
            // 1. Exact active lease key.
            if let Some((id, _)) = self
                .phone_leases
                .iter()
                .find(|(id, _)| id.eq_ignore_ascii_case(&q))
            {
                return Ok(id.clone());
            }
            // 2. Exact connected phone match (prevents a stale lease address from
            // shadowing a phone that currently owns that address).
            let connected: Vec<&str> = self
                .phones
                .phones
                .iter()
                .filter(|p| {
                    p.state != crate::phones::PhoneState::Missing
                        && (p.id.eq_ignore_ascii_case(&q)
                            || (!p.serial.is_empty() && p.serial.eq_ignore_ascii_case(&q))
                            || p.hardware_serial
                                .as_deref()
                                .is_some_and(|hs| hs.eq_ignore_ascii_case(&q))
                            || p.endpoint
                                .as_deref()
                                .is_some_and(|ep| ep.eq_ignore_ascii_case(&q)))
                })
                .map(|p| p.id.as_str())
                .collect();
            match connected.as_slice() {
                [one] => return Ok((*one).to_string()),
                [] => {}
                many => {
                    return Err(format!(
                        "`{target}` matches several phones: {}",
                        many.join(", ")
                    ));
                }
            }
            // 3. Exact match on lease aliases, stored serial, or stored name.
            let lease_hits: Vec<&String> = self
                .phone_leases
                .iter()
                .filter(|(id, lease)| {
                    self.phone_lease_aliases
                        .get(*id)
                        .is_some_and(|al| al.iter().any(|a| a.eq_ignore_ascii_case(&q)))
                        || (!lease.phone_serial.is_empty()
                            && lease.phone_serial.eq_ignore_ascii_case(&q))
                        || lease.phone_name.eq_ignore_ascii_case(&q)
                })
                .map(|(id, _)| id)
                .collect();
            match lease_hits.as_slice() {
                [one] => return Ok((*one).clone()),
                [] => {}
                many => {
                    let ids: Vec<&str> = many.iter().map(|s| s.as_str()).collect();
                    return Err(format!(
                        "`{target}` matches several leases: {}",
                        ids.join(", ")
                    ));
                }
            }
        }
        // 4. General phone lookup (following lease aliases for unleased rows),
        // then substring lease lookup.
        match crate::phones::pick_phone(&self.phones.phones, target) {
            Ok(p)
                if p.state == crate::phones::PhoneState::Missing
                    && !self.phone_leases.contains_key(&p.id) =>
            {
                Ok(self
                    .phone_lease_aliases
                    .iter()
                    .find(|(_, al)| al.iter().any(|a| a.eq_ignore_ascii_case(&p.id)))
                    .map_or_else(|| p.id.clone(), |(id, _)| id.clone()))
            }
            Ok(p) => Ok(p.id.clone()),
            Err(_) => self.resolve_lease_id(target),
        }
    }

    fn resolve_lease_id(&self, target: &str) -> Result<String, String> {
        let q = target.trim().to_ascii_lowercase();
        if let Some((id, _)) = self.phone_leases.iter().find(|(id, lease)| {
            id.eq_ignore_ascii_case(&q) || lease.phone_serial.eq_ignore_ascii_case(&q)
        }) {
            return Ok(id.clone());
        }
        let matches: Vec<&String> = self
            .phone_leases
            .iter()
            .filter(|(id, lease)| {
                self.phone_lease_aliases
                    .get(*id)
                    .is_some_and(|al| al.iter().any(|a| a.eq_ignore_ascii_case(&q)))
                    || lease.phone_name.eq_ignore_ascii_case(&q)
                    || id.to_ascii_lowercase().contains(&q)
                    || lease.phone_name.to_ascii_lowercase().contains(&q)
                    || lease.phone_serial.to_ascii_lowercase().contains(&q)
            })
            .map(|(id, _)| id)
            .collect();
        match matches.as_slice() {
            [one] => Ok((*one).clone()),
            [] => Err(format!("no phone or lease matches `{target}`")),
            many => {
                let ids: Vec<&str> = many.iter().map(|s| s.as_str()).collect();
                Err(format!(
                    "`{target}` matches several leases: {}",
                    ids.join(", ")
                ))
            }
        }
    }

    /// Releases an exclusive lease. When a lease is active and `!force`,
    /// requires a matching `holder` and (if supplied) matching lease `token`.
    /// Also resolves leases for unplugged phones no longer in the list.
    pub fn release_phone(
        &mut self,
        target: &str,
        holder: Option<&str>,
        token: Option<u64>,
        force: bool,
    ) -> Result<crate::phones::Phone, String> {
        let id = self.resolve_release_id(target, token)?;
        let Some(cur) = self.phone_leases.get(&id) else {
            return Err(format!("phone `{id}` is not held"));
        };
        if !force {
            match holder.map(|h| crate::sources::clean(h.trim())) {
                Some(ref want) if !want.is_empty() && cur.holder == *want => {}
                Some(ref want) if !want.is_empty() => {
                    return Err(format!(
                        "phone `{id}` is held by `{}`, not `{want}` (pass --force to override)",
                        cur.holder
                    ));
                }
                _ => {
                    return Err(format!(
                        "phone `{id}` is held by `{}` (pass --holder {} or --force)",
                        cur.holder, cur.holder
                    ));
                }
            }
            if let Some(want_tok) = token
                && cur.token != want_tok
            {
                return Err(format!(
                    "phone `{id}` lease changed (token mismatch); leaving newer lease in place"
                ));
            }
        }
        let removed_lease = self.phone_leases.remove(&id);
        self.phone_lease_aliases.remove(&id);
        self.sync_phone_leases();
        if let Some(p) = self.phones.phones.iter().find(|p| p.id == id).cloned() {
            return Ok(p);
        }
        let lease = removed_lease.ok_or_else(|| format!("phone `{id}` disappeared"))?;
        Ok(crate::phones::Phone {
            id,
            name: lease.phone_name,
            serial: lease.phone_serial,
            state: crate::phones::PhoneState::Missing,
            reachable: false,
            removed: true,
            ..Default::default()
        })
    }

    // ---- pairing

    pub fn set_discovering(&mut self, on: bool) {
        self.pairing.discovering = on;
        if !on {
            self.pairing.discover_until_ms = None;
            self.nearby_order.clear();
            self.nearby_sorted_at = 0;
        }
    }

    pub fn set_discover_until(&mut self, until_ms: Option<u64>) {
        self.pairing.discover_until_ms = until_ms;
    }

    pub fn discovering(&self) -> bool {
        self.pairing.discovering
    }

    pub fn set_pair_busy(&mut self, address: Option<String>) {
        self.pairing.busy = address;
        if self.pairing.busy.is_none() {
            self.pairing.stage = None;
        }
    }

    pub fn set_pair_stage(&mut self, stage: Option<PairStage>) {
        self.pairing.stage = stage;
    }

    pub fn set_confirm(&mut self, c: Option<Confirm>) {
        self.pairing.confirm = c;
    }

    pub fn set_display(&mut self, c: Option<Confirm>) {
        self.pairing.display = c;
    }

    pub fn set_pin(&mut self, p: Option<PinPrompt>) {
        self.pairing.pin = p;
    }

    pub fn set_pair_error(&mut self, e: Option<PairError>) {
        self.pairing.error = e;
    }

    /// The name BlueZ gives the device at `path`, for the agent's questions.
    pub fn bt_by_path(&self, path: &str) -> Option<(String, String)> {
        self.bt
            .get(path)
            .map(|d| (d.address.clone(), d.name.clone()))
    }

    /// Whether the device at `path` is already marked Trusted in BlueZ.
    pub fn bt_trusted_by_path(&self, path: &str) -> bool {
        self.bt.get(path).is_some_and(|d| d.trusted)
    }

    /// Updates cached nearby ordering with a 2-second hysteresis so RSSI
    /// jitter does not shuffle rows right under the pointer.
    fn refresh_nearby_order(&mut self, now: u64) {
        if !self.pairing.discovering {
            self.nearby_order.clear();
            self.nearby_sorted_at = 0;
            return;
        }
        let known = by_address(&self.bt);
        let mut named: Vec<&BtDevice> = known
            .into_iter()
            .filter(|d| !d.paired && !d.connected && !d.is_unnamed())
            .collect();
        let rank = |d: &&BtDevice| {
            let known_kind = d.kind() != Kind::Other;
            let bucket = d.rssi.map_or(i16::MIN, |r| (r / 5) * 5);
            (
                std::cmp::Reverse(known_kind),
                std::cmp::Reverse(bucket),
                d.name.to_lowercase(),
            )
        };
        let resort =
            self.nearby_order.is_empty() || now.saturating_sub(self.nearby_sorted_at) >= 2_000;
        if resort {
            named.sort_by_key(rank);
            self.nearby_order = named.iter().map(|d| d.address.clone()).collect();
            self.nearby_sorted_at = now;
            return;
        }
        let present: std::collections::HashSet<&str> =
            named.iter().map(|d| d.address.as_str()).collect();
        self.nearby_order.retain(|a| present.contains(a.as_str()));
        let existing: std::collections::HashSet<String> =
            self.nearby_order.iter().cloned().collect();
        let mut added: Vec<&BtDevice> = named
            .into_iter()
            .filter(|d| !existing.contains(&d.address))
            .collect();
        added.sort_by_key(rank);
        for d in added {
            self.nearby_order.push(d.address.clone());
        }
    }

    /// The Pair tab's state: named devices sorted by kind/RSSI (with
    /// hysteresis), and unnamed devices kept separate sorted by RSSI.
    pub fn pairing(&self) -> Pairing {
        let mut p = self.pairing.clone();
        if !p.discovering && p.busy.is_none() {
            p.nearby.clear();
            p.unnamed.clear();
            return p;
        }
        let to_nearby = |d: &BtDevice, unnamed: bool| Nearby {
            address: d.address.clone(),
            name: d.name.clone(),
            kind: d.kind(),
            rssi: d.rssi,
            unnamed,
            vendor: d.vendor().map(String::from),
            transport: d.inferred_transport(),
        };
        let known = by_address(&self.bt);
        let mut named: Vec<Nearby> = known
            .iter()
            .filter(|d| !d.paired && !d.connected && !d.is_unnamed())
            .map(|d| to_nearby(d, false))
            .collect();
        let pos: HashMap<&str, usize> = self
            .nearby_order
            .iter()
            .enumerate()
            .map(|(i, a)| (a.as_str(), i))
            .collect();
        named.sort_by_key(|n| {
            let p_idx = pos.get(n.address.as_str()).copied().unwrap_or(usize::MAX);
            let known_kind = n.kind != Kind::Other;
            let bucket = n.rssi.map_or(i16::MIN, |r| (r / 5) * 5);
            (
                p_idx,
                std::cmp::Reverse(known_kind),
                std::cmp::Reverse(bucket),
                n.name.to_lowercase(),
            )
        });
        let mut unnamed: Vec<Nearby> = known
            .iter()
            .filter(|d| !d.paired && !d.connected && d.is_unnamed())
            .map(|d| to_nearby(d, true))
            .collect();
        unnamed.sort_by_key(|n| {
            (
                std::cmp::Reverse(n.rssi.unwrap_or(i16::MIN)),
                n.address.clone(),
            )
        });
        unnamed.truncate(40);
        p.nearby = named;
        p.unnamed = unnamed;
        p
    }

    /// A device's wear, from the history (`None`: not wearing).
    pub fn set_wear(&mut self, id: &str, percent: Option<u16>) {
        match percent {
            Some(p) => self.wear.insert(id.to_string(), p),
            None => self.wear.remove(id),
        };
    }

    /// The next call on the calendar, from Timetable.
    pub fn set_call(&mut self, call: Option<crate::calls::Call>) {
        self.call = call;
    }

    /// Advances the yard's clock without a device change (for calendar polls).
    pub fn set_now(&mut self, now: u64) {
        self.now = self.now.max(now);
    }

    pub fn call(&self) -> Option<&crate::calls::Call> {
        self.call.as_ref()
    }

    pub fn call_warnings(&self) -> Vec<crate::calls::CallWarning> {
        if self.cfg.calls.enabled {
            crate::calls::warnings(
                &self.last,
                self.call.as_ref(),
                &self.cfg.calls.kinds,
                self.now,
            )
        } else {
            vec![]
        }
    }

    // ---- the merge

    fn merged(&self) -> Vec<Device> {
        let mut out = vec![];
        let mut claimed = std::collections::HashSet::new();
        // The headset's own Bluetooth side folds into the headset.
        let headset_bt = self
            .cfg
            .headset
            .bluetooth
            .as_deref()
            .map(str::to_ascii_uppercase)
            .filter(|_| self.headset.is_some());
        for d in by_address(&self.bt) {
            if !d.paired && !d.connected {
                continue;
            }
            if headset_bt.as_deref() == Some(d.address.as_str()) {
                continue;
            }
            let up = self
                .up
                .values()
                .find(|u| u.bt_address().as_deref() == Some(d.address.as_str()));
            if let Some(u) = up {
                claimed.insert(u.path.clone());
            }
            let (battery, charging) = match (d.connected, up) {
                (false, _) => (None, None),
                (true, Some(u)) if u.percent.is_some() => (u.percent, Some(u.charging())),
                (true, _) => (d.battery, None),
            };
            let kind = match (d.kind(), up) {
                (Kind::Other, Some(u)) => u.device_kind(),
                (k, _) => k,
            };
            let (transport, link_role) = if d.connected {
                self.hci_links
                    .get(&d.address)
                    .copied()
                    .map(|(t, r)| (Some(t), Some(r)))
                    .unwrap_or_else(|| (d.inferred_transport(), None))
            } else {
                (d.inferred_transport(), None)
            };
            out.push(Device {
                id: format!("bt:{}", d.address.to_ascii_lowercase()),
                kind,
                name: d.name.clone(),
                connected: d.connected,
                battery_percent: battery,
                charging,
                via: Via::Bluetooth,
                address: Some(d.address.clone()),
                trusted: Some(d.trusted),
                transport,
                link_role,
                rssi: d.connected.then_some(d.rssi).flatten(),
                capabilities: d.capabilities(),
                ..Default::default()
            });
        }
        for u in self.up.values() {
            if claimed.contains(&u.path) || !u.is_peripheral() {
                continue;
            }
            if u.bt_address().is_some_and(|a| self.forgotten.contains(&a)) {
                continue;
            }
            out.push(Device {
                id: u.id(),
                kind: u.device_kind(),
                name: u.name(),
                connected: u.present,
                battery_percent: u.percent.filter(|_| u.present),
                charging: u.present.then(|| u.charging()),
                via: Via::Upower,
                ..Default::default()
            });
        }
        for g in self.ghosts.values() {
            // A controller first seen on its cable, then paired: one device.
            let listed = out.iter().any(|d| {
                d.id == g.id
                    || d.address
                        .as_deref()
                        .is_some_and(|a| g.id.eq_ignore_ascii_case(&format!("upower:{a}")))
            });
            if !listed {
                out.push(Device {
                    connected: false,
                    battery_percent: None,
                    charging: None,
                    ..g.clone()
                });
            }
        }
        if let Some(h) = &self.headset {
            let r = h.reading.filter(|_| h.present);
            let linked = r.is_some_and(|r| r.linked);
            let bt = headset_bt
                .as_deref()
                .and_then(|a| self.bt_at(a))
                .filter(|d| d.paired || d.connected);
            let (transport, link_role) = bt
                .filter(|d| d.connected)
                .map(|d| {
                    self.hci_links
                        .get(&d.address)
                        .copied()
                        .map(|(t, r)| (Some(t), Some(r)))
                        .unwrap_or_else(|| (d.inferred_transport(), None))
                })
                .unwrap_or((None, None));
            out.push(Device {
                id: crate::headset::device_id(),
                kind: Kind::Headset,
                name: h.name.clone(),
                connected: linked,
                battery_percent: r.and_then(|r| r.battery).filter(|_| linked),
                charging: linked.then(|| r.is_some_and(|r| r.charging)),
                via: Via::BaseStation,
                address: bt.map(|d| d.address.clone()),
                bt_connected: bt.map(|d| d.connected),
                trusted: bt.map(|d| d.trusted),
                transport,
                link_role,
                rssi: bt.filter(|d| d.connected).and_then(|d| d.rssi),
                capabilities: bt.map(BtDevice::capabilities).unwrap_or_default(),
                tuning: self.can_tune.then_some(self.tuning),
                ..Default::default()
            });
        }
        if self.cfg.deck.enabled
            && let Some(peer) = self
                .cfg
                .deck
                .peer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let r = self.deck.filter(|r| r.connected);
            let cleaned = crate::sources::clean(&self.cfg.deck.name);
            let name = if cleaned.is_empty() {
                "Steam Deck".to_string()
            } else {
                cleaned
            };
            out.push(Device {
                id: crate::deck::device_id(peer),
                kind: Kind::Deck,
                name,
                connected: r.is_some(),
                battery_percent: r.and_then(|r| r.battery_percent),
                charging: r.and_then(|r| r.charging),
                via: Via::Switchyard,
                ..Default::default()
            });
        }
        out.sort_by(|a, b| {
            b.connected
                .cmp(&a.connected)
                .then(kind_rank(a.kind).cmp(&kind_rank(b.kind)))
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        for (l, s) in &self.lights {
            out.push(Device {
                id: format!("light:{}", l.name),
                kind: Kind::Lights,
                name: light_name(l),
                connected: s.is_some(),
                battery_percent: None,
                charging: None,
                via: Via::Network,
                light: *s,
                role: l.role.clone(),
                ..Default::default()
            });
        }
        out
    }

    /// Works out the devices now and says which changed since the last
    /// refresh.
    pub fn refresh(&mut self, now: u64) -> Vec<Change> {
        self.now = now;
        self.refresh_nearby_order(now);
        // Found on a preset at the start (or after a restart): that is the
        // one they should stay on.
        if self.applied.is_none() {
            self.applied = crate::elgato::matching_preset(&self.cfg, &self.light_states())
                .map(|p| p.name.clone());
        }
        let mut devices = self.merged();
        let mut changes = vec![];
        for d in &mut devices {
            let before = self.last.iter().find(|o| o.id == d.id);
            let connection = before.is_none_or(|o| o.connected != d.connected);
            if connection {
                self.since.insert(d.id.clone(), now);
            }
            d.since = self.since.get(&d.id).copied().unwrap_or(now);
            d.wear_percent = self.wear.get(&d.id).copied();
            (d.hours_left, d.hours_in_use) = match (self.drains.get(&d.id), d.battery_percent) {
                (Some(drain), Some(p)) if d.connected && d.charging != Some(true) => {
                    (Some(drain.hours_left(p, 0)), drain.hours_in_use(p, 0))
                }
                _ => (None, None),
            };
            let battery = before.is_some_and(|o| {
                o.battery_percent != d.battery_percent || o.charging != d.charging
            });
            let other = before.is_some_and(|o| {
                o.bt_connected != d.bt_connected
                    || o.name != d.name
                    || o.light != d.light
                    || o.hours_left != d.hours_left
                    || o.hours_in_use != d.hours_in_use
                    || o.wear_percent != d.wear_percent
                    || o.trusted != d.trusted
                    || o.transport != d.transport
                    || o.link_role != d.link_role
                    || o.rssi != d.rssi
                    || o.capabilities != d.capabilities
                    || o.tuning != d.tuning
            });
            if connection || battery || other {
                changes.push(Change {
                    device: d.clone(),
                    connection,
                    battery,
                    first: before.is_none(),
                    removed: false,
                });
            }
            if d.via == Via::Upower {
                self.ghosts.insert(d.id.clone(), d.clone());
            }
        }
        // A device that left the list (a Bluetooth device forgotten) is
        // reported once, disconnected. It is a disconnect only if it was
        // connected.
        for o in &self.last {
            if !devices.iter().any(|d| d.id == o.id) {
                changes.push(Change {
                    device: Device {
                        connected: false,
                        battery_percent: None,
                        charging: None,
                        ..o.clone()
                    },
                    connection: o.connected,
                    battery: false,
                    first: false,
                    removed: true,
                });
            }
        }
        self.last = devices;
        changes
    }

    pub fn devices(&self) -> &[Device] {
        &self.last
    }

    pub fn lights(&self) -> Lights {
        let states = self.light_states();
        let presets = self
            .cfg
            .preset
            .iter()
            .map(|p| PresetInfo {
                name: p.name.clone(),
                summary: p.summary(),
            })
            .collect();
        let applied = self.applied.as_deref().and_then(|n| self.cfg.preset(n));
        let drift = applied
            .map(|p| crate::elgato::drift(&self.cfg, p, &states))
            .unwrap_or_default()
            .into_iter()
            .map(|(light, state)| Drift {
                name: self
                    .cfg
                    .light
                    .iter()
                    .find(|l| l.name == light)
                    .map(light_name)
                    .unwrap_or_else(|| light.clone()),
                light,
                state,
            })
            .collect();
        Lights {
            applied: applied.map(|p| p.name.clone()),
            drift,
            configured: self.lights.len(),
            reachable: states.iter().filter(|(_, s)| s.is_some()).count(),
            on: states.iter().any(|(_, s)| s.is_some_and(|s| s.on)),
            preset: crate::elgato::matching_preset(&self.cfg, &states).map(|p| p.name.clone()),
            presets,
            default_preset: self.cfg.default_preset().map(|p| p.name.clone()),
        }
    }

    /// The snapshot as of the last refresh.
    pub fn snapshot(&self) -> Snapshot {
        let t = self.cfg.thresholds();
        let devices = self.last.clone();
        let calls = self.call_warnings();
        let mut level = devices
            .iter()
            .map(|d| d.level(&t))
            .max()
            .unwrap_or(Level::Quiet);
        if !calls.is_empty() {
            level = level.max(Level::Amber);
        }
        let pairing = self.pairing();
        if pairing.confirm.is_some() || pairing.pin.is_some() {
            level = level.max(Level::Amber);
        }
        if let Some(a) = &self.adapter_health {
            match a.state {
                AdapterState::FirmwareStuck => level = Level::Red,
                AdapterState::OnboardConflict => level = level.max(Level::Amber),
                _ => {}
            }
        }
        if devices.iter().any(|d| {
            (d.connected || d.bt_connected == Some(true))
                && d.transport == Some(LinkTransport::Classic)
                && d.link_role == Some(LinkRole::Peripheral)
        }) {
            level = level.max(Level::Amber);
        }
        let camera_presets: Vec<_> = self.cfg.camera_preset.iter().map(|p| p.info()).collect();
        let mut camera = self.camera.clone();
        camera.active_preset = crate::camera::matching_preset(&camera_presets, &camera.controls);
        camera.presets = camera_presets;
        let scenes = self
            .cfg
            .scene
            .iter()
            .map(|s| SceneInfo {
                name: s.name.clone(),
                description: s.description.clone(),
                summary: s.summary(),
            })
            .collect();
        Snapshot {
            pairing,
            calls,
            lamp: lamp_device(&devices, &t).map(|d| d.id.clone()),
            devices,
            lights: self.lights(),
            level,
            thresholds: t,
            bluetooth: self.bluetooth,
            adapter: self.adapter_health.clone(),
            volumes: self.volumes.clone(),
            session_locked: self.session_locked,
            unlock_prompt: self.unlock_prompt.clone(),
            mat: self.mat.clone(),
            camera,
            scenes,
            active_scene: self.active_scene.clone(),
            scene_results: self.scene_results.clone(),
            active_triggers: self.active_triggers.clone(),
            phones: self.phones.clone(),
        }
    }
}

/// Which of two entries for one address counts: connected before paired
/// before merely seen, then the first adapter's.
fn claim(d: &BtDevice) -> (bool, bool, std::cmp::Reverse<&str>) {
    (d.connected, d.paired, std::cmp::Reverse(d.path.as_str()))
}

/// Every address BlueZ knows, once each, in address order.
fn by_address(bt: &BTreeMap<String, BtDevice>) -> Vec<&BtDevice> {
    let mut best: BTreeMap<&str, &BtDevice> = BTreeMap::new();
    for d in bt.values() {
        let e = best.entry(d.address.as_str()).or_insert(d);
        if claim(d) > claim(e) {
            *e = d;
        }
    }
    best.into_values().collect()
}

fn kind_rank(k: Kind) -> u8 {
    match k {
        Kind::Mouse => 0,
        Kind::Keyboard => 1,
        Kind::Headset => 2,
        Kind::Controller => 3,
        Kind::Deck => 4,
        Kind::Other => 5,
        Kind::Lights => 6,
    }
}

/// `Left light`.
fn light_name(l: &LightConfig) -> String {
    let mut c = l.name.chars();
    let name = match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    };
    format!("{name} light")
}

/// The device the lamp shows: the connected battery that runs out first,
/// those not charging first, then the most urgent level, then the fewest
/// hours of use left where the history knows, then the lowest percent.
pub fn lamp_device<'a>(devices: &'a [Device], t: &crate::model::Thresholds) -> Option<&'a Device> {
    devices
        .iter()
        .filter(|d| d.connected && d.battery_percent.is_some())
        .min_by_key(|d| {
            (
                d.charging == Some(true),
                std::cmp::Reverse(d.level(t)),
                d.hours_to_empty().map_or(u64::MAX, |h| (h * 60.0) as u64),
                d.battery_percent,
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::Value;

    fn mouse_bt(connected: bool) -> BtDevice {
        BtDevice {
            path: "/org/bluez/hci0/dev_DF_53_2C_74_9A_18".into(),
            address: "DF:53:2C:74:9A:18".into(),
            name: "MX Master 3S".into(),
            icon: Some("input-mouse".into()),
            paired: true,
            trusted: true,
            connected,
            battery: Some(85),
            ..Default::default()
        }
    }

    fn mouse_up(percent: u8, state: u32) -> UpDevice {
        UpDevice {
            path: "/org/freedesktop/UPower/devices/battery_hidpp_battery_1".into(),
            native: "hidpp_battery_1".into(),
            serial: "df:53:2c:74:9a:18".into(),
            model: "MX Master 3S".into(),
            vendor: "Logitech".into(),
            kind: 5,
            percent: Some(percent),
            state,
            present: true,
            power_supply: false,
        }
    }

    /// One powered adapter.
    fn on() -> Vec<(String, bool)> {
        vec![("/org/bluez/hci0".into(), true)]
    }

    fn yard() -> Yard {
        Yard::new(Config::parse(include_str!("../../../packaging/examples/config.toml")).unwrap())
    }

    #[test]
    fn one_mouse_from_two_sources() {
        let mut y = yard();
        y.bluez_reset(vec![mouse_bt(true)], on());
        y.upower_reset(vec![mouse_up(80, 2)]);
        y.refresh(1);
        let s = y.snapshot();
        let mice: Vec<&Device> = s.devices.iter().filter(|d| d.kind == Kind::Mouse).collect();
        assert_eq!(mice.len(), 1);
        let m = mice[0];
        assert_eq!(m.id, "bt:df:53:2c:74:9a:18");
        // UPower's reading wins, and it knows about charging.
        assert_eq!(m.battery_percent, Some(80));
        assert_eq!(m.charging, Some(false));
        assert_eq!(s.lamp.as_deref(), Some(m.id.as_str()));
        assert_eq!(s.bluetooth, Some(true));
    }

    #[test]
    fn a_new_sysfs_index_is_the_same_mouse() {
        let mut y = yard();
        y.bluez_reset(vec![mouse_bt(true)], on());
        y.upower_reset(vec![mouse_up(80, 2)]);
        y.refresh(1);
        y.upower_removed("/org/freedesktop/UPower/devices/battery_hidpp_battery_1");
        let mut again = mouse_up(80, 2);
        again.path = "/org/freedesktop/UPower/devices/battery_hidpp_battery_2".into();
        again.native = "hidpp_battery_2".into();
        y.upower_device(again);
        let ch = y.refresh(2);
        assert!(ch.is_empty(), "{ch:?}");
        assert_eq!(
            y.devices().iter().filter(|d| d.kind == Kind::Mouse).count(),
            1
        );
    }

    #[test]
    fn bluez_alone_and_disconnects() {
        let mut y = yard();
        y.bluez_reset(vec![mouse_bt(true)], on());
        let ch = y.refresh(1);
        assert!(ch.iter().all(|c| c.first));
        let m = &y.devices()[0];
        assert_eq!(m.battery_percent, Some(85));
        assert_eq!(m.charging, None);
        let path = mouse_bt(true).path;
        let mut off = Props::new();
        off.insert("Connected".into(), Value::Bool(false));
        y.bluez_changed(&path, &off);
        let ch = y.refresh(5);
        assert_eq!(ch.len(), 1);
        assert!(ch[0].connection);
        assert!(!ch[0].first);
        let m = &ch[0].device;
        assert!(!m.connected);
        assert_eq!(m.battery_percent, None);
        assert_eq!(m.since, 5);
        // Still listed: it is paired.
        assert!(y.devices().iter().any(|d| d.id == m.id));
    }

    #[test]
    fn forgotten_devices_leave() {
        let mut y = yard();
        y.bluez_reset(vec![mouse_bt(true)], on());
        y.refresh(1);
        y.bluez_removed(&mouse_bt(true).path);
        let ch = y.refresh(2);
        assert_eq!(ch.len(), 1);
        assert!(!ch[0].device.connected);
        assert!(!y.devices().iter().any(|d| d.kind == Kind::Mouse));
    }

    /// UPower still lists a forgotten mouse for a moment, and its battery
    /// used to come back as a device of its own that never left.
    #[test]
    fn a_forgotten_device_does_not_come_back_as_its_battery() {
        let mut y = yard();
        y.bluez_reset(vec![mouse_bt(true)], on());
        y.upower_reset(vec![mouse_up(80, 2)]);
        y.refresh(1);
        y.bluez_removed(&mouse_bt(true).path);
        let ch = y.refresh(2);
        assert_eq!(ch.len(), 1, "{ch:?}");
        assert!(ch[0].removed && ch[0].connection);
        y.upower_removed(&mouse_up(80, 2).path);
        assert!(y.refresh(3).is_empty());
        assert!(!y.devices().iter().any(|d| d.kind == Kind::Mouse));
        // A pad on its cable, with an address BlueZ never knew, still shows.
        y.upower_device(mouse_up(80, 2));
        y.refresh(4);
        assert_eq!(y.devices()[0].via, Via::Upower);
    }

    /// Forgetting a device that was not connected used to change nothing, so
    /// the drawer and `coupler watch` kept it.
    #[test]
    fn forgetting_an_absent_device_is_a_change() {
        let mut y = yard();
        y.bluez_reset(vec![mouse_bt(false)], on());
        y.refresh(1);
        y.bluez_removed(&mouse_bt(false).path);
        let ch = y.refresh(2);
        assert_eq!(ch.len(), 1);
        assert!(ch[0].removed);
        assert!(!ch[0].connection, "it did not disconnect just now");
    }

    #[test]
    fn two_adapters_are_one_bluetooth() {
        let mut y = yard();
        let (hci0, hci1) = ("/org/bluez/hci0", "/org/bluez/hci1");
        let mut other = mouse_bt(false);
        other.path = "/org/bluez/hci1/dev_DF_53_2C_74_9A_18".into();
        other.paired = false;
        // The second adapter's stale entry must not hide the connected one.
        y.bluez_reset(
            vec![mouse_bt(true), other.clone()],
            vec![(hci0.into(), true), (hci1.into(), false)],
        );
        y.refresh(1);
        let mice = |y: &Yard| {
            y.devices()
                .iter()
                .filter(|d| d.kind == Kind::Mouse)
                .map(|d| d.connected)
                .collect::<Vec<_>>()
        };
        assert_eq!(mice(&y), vec![true]);
        assert_eq!(
            y.bt_path("df:53:2c:74:9a:18"),
            Some(mouse_bt(true).path.as_str())
        );
        // Switching off the spare leaves Bluetooth on.
        y.adapter_powered(hci1, true);
        y.adapter_powered(hci1, false);
        assert_eq!(y.snapshot().bluetooth, Some(true));
        assert_eq!(y.adapter(), Some(hci0));
        y.adapter_powered(hci1, true);
        y.adapter_powered(hci0, false);
        assert_eq!(y.snapshot().bluetooth, Some(true));
        assert_eq!(y.adapter(), Some(hci1));
        // Dropped by one adapter only: still there.
        y.bluez_removed(&other.path);
        assert_eq!(mice(&y), vec![true]);
    }

    #[test]
    fn a_silent_base_station_has_no_reading() {
        let mut y = yard();
        y.base_station(Some("Arctis Nova Pro"));
        y.headset(Reading {
            linked: true,
            battery: Some(75),
            charging: false,
        });
        y.refresh(1);
        y.headset_silent();
        let ch = y.refresh(2);
        assert_eq!(ch.len(), 1);
        assert!(!ch[0].device.connected);
        assert_eq!(ch[0].device.battery_percent, None);
    }

    #[test]
    fn unpaired_strangers_stay_out() {
        let mut y = yard();
        let mut stranger = mouse_bt(false);
        stranger.paired = false;
        y.bluez_reset(vec![stranger], on());
        y.refresh(1);
        assert!(!y.devices().iter().any(|d| d.kind == Kind::Mouse));
    }

    #[test]
    fn dongle_devices_stay_once_seen() {
        let mut y = yard();
        let mut kb = mouse_up(40, 1);
        kb.path = "/k".into();
        kb.serial = "4082-1234".into();
        kb.model = "K850".into();
        kb.kind = 6;
        y.upower_reset(vec![kb]);
        y.refresh(1);
        let k = y
            .devices()
            .iter()
            .find(|d| d.kind == Kind::Keyboard)
            .unwrap();
        assert_eq!(k.charging, Some(true));
        assert_eq!(k.via, Via::Upower);
        y.upower_removed("/k");
        let ch = y.refresh(2);
        assert_eq!(ch.len(), 1);
        let k = &ch[0].device;
        assert!(!k.connected);
        assert_eq!(k.battery_percent, None);
        assert!(y.devices().iter().any(|d| d.id == "upower:4082-1234"));
    }

    #[test]
    fn the_headset_follows_its_base() {
        let mut y = yard();
        y.refresh(0);
        assert!(!y.devices().iter().any(|d| d.kind == Kind::Headset));
        y.base_station(Some("Arctis Nova Pro"));
        y.headset(Reading {
            linked: false,
            battery: None,
            charging: false,
        });
        let ch = y.refresh(1);
        let h = &ch
            .iter()
            .find(|c| c.device.kind == Kind::Headset)
            .unwrap()
            .device;
        assert_eq!(h.id, "hid:1038:12e0");
        assert!(!h.connected);
        assert_eq!(h.charging, None);
        y.headset(Reading {
            linked: true,
            battery: Some(75),
            charging: false,
        });
        let ch = y.refresh(2);
        assert_eq!(ch.len(), 1);
        assert!(ch[0].connection);
        assert_eq!(ch[0].device.battery_percent, Some(75));
        assert_eq!(ch[0].device.charging, Some(false));
        // The same reading again changes nothing.
        y.headset(Reading {
            linked: true,
            battery: Some(75),
            charging: false,
        });
        assert!(y.refresh(3).is_empty());
        y.base_station(None);
        let ch = y.refresh(4);
        assert!(!ch[0].device.connected);
        assert!(y.devices().iter().any(|d| d.kind == Kind::Headset));
    }

    #[test]
    fn the_lamp_shows_the_lowest_battery() {
        let mut y = yard();
        y.bluez_reset(vec![mouse_bt(true)], on());
        y.upower_reset(vec![mouse_up(20, 2)]);
        y.base_station(Some("Arctis Nova Pro"));
        y.headset(Reading {
            linked: true,
            battery: Some(13),
            charging: true,
        });
        y.refresh(1);
        let s = y.snapshot();
        // The headset is lower but charging, so the mouse shows.
        assert_eq!(s.lamp.as_deref(), Some("bt:df:53:2c:74:9a:18"));
        assert_eq!(s.level, Level::Amber);
        assert_eq!(s.low(), 1);
    }

    #[test]
    fn the_headsets_bluetooth_side_is_the_headset() {
        let mut cfg = y_cfg();
        cfg.headset.bluetooth = Some("28:9a:4b:3d:60:cb".into());
        let mut y = Yard::new(cfg);
        let bt = BtDevice {
            path: "/org/bluez/hci0/dev_28_9A_4B_3D_60_CB".into(),
            address: "28:9A:4B:3D:60:CB".into(),
            name: "Arctis Nova Pro".into(),
            icon: Some("audio-headset".into()),
            paired: true,
            trusted: true,
            connected: true,
            battery: None,
            ..Default::default()
        };
        y.bluez_reset(vec![bt], on());
        y.base_station(Some("Arctis Nova Pro"));
        y.headset(Reading {
            linked: false,
            battery: None,
            charging: false,
        });
        y.refresh(1);
        let s = y.snapshot();
        let headsets: Vec<&Device> = s
            .devices
            .iter()
            .filter(|d| d.kind == Kind::Headset)
            .collect();
        assert_eq!(headsets.len(), 1);
        let h = headsets[0];
        assert_eq!(h.id, "hid:1038:12e0");
        // Only Bluetooth is up: not connected for the audio switch.
        assert!(!h.connected);
        assert_eq!(h.bt_connected, Some(true));
        assert_eq!(h.address.as_deref(), Some("28:9A:4B:3D:60:CB"));
        // Without the key, two devices.
        let mut y2 = yard();
        y2.bluez_reset(y.bt.values().cloned().collect(), on());
        y2.base_station(Some("Arctis Nova Pro"));
        y2.refresh(1);
        assert_eq!(
            y2.snapshot()
                .devices
                .iter()
                .filter(|d| d.kind == Kind::Headset)
                .count(),
            2
        );
    }

    fn y_cfg() -> Config {
        Config::parse(include_str!("../../../packaging/examples/config.toml")).unwrap()
    }

    #[test]
    fn nearby_while_discovering() {
        let mut y = yard();
        let dev = |addr: &str, name: &str, paired| BtDevice {
            path: format!("/org/bluez/hci0/dev_{}", addr.replace(':', "_")),
            address: addr.into(),
            name: name.into(),
            icon: Some("input-keyboard".into()),
            paired,
            trusted: false,
            connected: false,
            battery: None,
            ..Default::default()
        };
        y.bluez_reset(
            vec![
                dev("AA:00:00:00:00:01", "MX Keys", false),
                dev("AA:00:00:00:00:02", "AA-00-00-00-00-02", false),
                dev("AA:00:00:00:00:03", "Paired one", true),
            ],
            on(),
        );
        y.refresh(1);
        // Not discovering: nothing to offer, and nothing unpaired listed.
        assert!(y.snapshot().pairing.nearby.is_empty());
        assert_eq!(
            y.snapshot()
                .devices
                .iter()
                .filter(|d| d.via == Via::Bluetooth)
                .count(),
            1
        );
        y.set_discovering(true);
        let p = y.snapshot().pairing;
        assert_eq!(p.nearby.len(), 1);
        assert_eq!(p.nearby[0].name, "MX Keys");
        assert_eq!(p.nearby[0].kind, Kind::Keyboard);
        // A passkey to confirm turns the lamp amber: a decision to make.
        y.set_confirm(Some(Confirm {
            address: "AA:00:00:00:00:01".into(),
            name: "MX Keys".into(),
            passkey: "012345".into(),
            ..Default::default()
        }));
        assert_eq!(y.snapshot().level, Level::Amber);
        assert_eq!(
            y.bt_by_path("/org/bluez/hci0/dev_AA_00_00_00_00_01")
                .unwrap()
                .1,
            "MX Keys"
        );
    }

    #[test]
    fn nearby_rssi_hysteresis_and_unnamed_split() {
        let mut y = yard();
        let mk = |addr: &str, name: &str, rssi: i16, kind: Option<&str>| BtDevice {
            path: format!("/org/bluez/hci0/dev_{}", addr.replace(':', "_")),
            address: addr.into(),
            name: name.into(),
            icon: kind.map(String::from),
            rssi: Some(rssi),
            ..Default::default()
        };
        y.bluez_reset(
            vec![
                mk("AA:00:00:00:00:01", "Far Keys", -72, Some("input-keyboard")),
                mk("AA:00:00:00:00:02", "Close Pad", -42, Some("input-gaming")),
                mk("AA:00:00:00:00:03", "AA-00-00-00-00-03", -50, None),
            ],
            on(),
        );
        y.set_discovering(true);
        y.refresh(1_000);
        let p = y.snapshot().pairing;
        assert_eq!(p.nearby.len(), 2);
        assert_eq!(p.nearby[0].address, "AA:00:00:00:00:02");
        assert_eq!(p.unnamed.len(), 1);
        assert_eq!(p.unnamed[0].address, "AA:00:00:00:00:03");

        // Within 2 seconds, RSSI flip must not reorder rows.
        let mut flip = Props::new();
        flip.insert("RSSI".into(), Value::Int(-35));
        y.bluez_changed("/org/bluez/hci0/dev_AA_00_00_00_00_01", &flip);
        y.refresh(2_500);
        assert_eq!(y.snapshot().pairing.nearby[0].address, "AA:00:00:00:00:02");

        // Past 2 seconds, reorder takes effect.
        y.refresh(3_100);
        assert_eq!(y.snapshot().pairing.nearby[0].address, "AA:00:00:00:00:01");

        // Invalidating RSSI clears the cached signal value.
        y.bluez_invalidated(
            "/org/bluez/hci0/dev_AA_00_00_00_00_01",
            &["RSSI".to_string()],
        );
        y.refresh(3_200);
        assert_eq!(y.snapshot().pairing.nearby[0].rssi, None);
    }

    #[test]
    fn peripheral_classic_and_firmware_stuck_color_lamp() {
        let mut y = yard();
        let mut spk = mouse_bt(true);
        spk.address = "28:9A:4B:3D:60:CB".into();
        spk.path = "/org/bluez/hci0/dev_28_9A_4B_3D_60_CB".into();
        spk.icon = Some("audio-headset".into());
        spk.battery = None;
        y.bluez_reset(vec![spk], on());
        let mut links = HashMap::new();
        links.insert(
            "28:9A:4B:3D:60:CB".into(),
            (LinkTransport::Classic, LinkRole::Peripheral),
        );
        y.set_hci_links(links);
        y.refresh(1);
        assert_eq!(y.snapshot().level, Level::Amber);
        y.set_adapter_health(Some(AdapterHealth {
            state: AdapterState::FirmwareStuck,
            label: "UB500".into(),
            can_reset_ub500: true,
            ..Default::default()
        }));
        assert_eq!(y.snapshot().level, Level::Red);
    }

    #[test]
    fn a_call_the_headset_wont_last() {
        let mut y = yard();
        y.base_station(Some("Arctis Nova Pro"));
        y.headset(Reading {
            linked: true,
            battery: Some(75),
            charging: false,
        });
        // 15 hours left: quiet on its own.
        y.set_drain(
            &crate::headset::device_id(),
            Some(crate::forecast::Drain {
                per_hour: 5.0,
                hours: 100.0,
                in_use_per_hour: None,
            }),
        );
        y.refresh(0);
        assert_eq!(y.snapshot().level, Level::Quiet);
        // A call that runs until hour 20.
        y.set_call(Some(crate::calls::Call {
            uid: "c".into(),
            title: "Offsite".into(),
            start: 3_600_000,
            end: 20 * 3_600_000,
        }));
        let s = y.snapshot();
        assert_eq!(s.calls.len(), 1);
        assert_eq!(s.level, Level::Amber);
        y.set_call(None);
        assert!(y.snapshot().calls.is_empty());
    }

    #[test]
    fn call_warnings_use_updated_now() {
        let mut y = yard();
        // Disable amber_hours so only call warnings turn the lamp amber at 5h left.
        let mut cfg = y.config().clone();
        cfg.battery.amber_hours = 0;
        y.set_config(cfg);
        y.base_station(Some("Arctis Nova Pro"));
        y.headset(Reading {
            linked: true,
            battery: Some(50),
            charging: false,
        });
        // 5 hours left at 10% per hour.
        y.set_drain(
            &crate::headset::device_id(),
            Some(crate::forecast::Drain {
                per_hour: 10.0,
                hours: 100.0,
                in_use_per_hour: None,
            }),
        );
        y.refresh(0);
        // At t = 18h, a call ending at 20h needs 2h (< 5h): no warning.
        // A stale clock at t = 0 would have demanded 20h and warned falsely.
        y.set_now(18 * 3_600_000);
        y.set_call(Some(crate::calls::Call {
            uid: "soon".into(),
            title: "Sync".into(),
            start: 19 * 3_600_000,
            end: 20 * 3_600_000,
        }));
        assert!(y.call_warnings().is_empty());
        assert_eq!(y.snapshot().level, Level::Quiet);
        // A call ending at 24h needs 6h (> 5h) at 18h, then 4h (< 5h) at 20h.
        y.set_call(Some(crate::calls::Call {
            uid: "long".into(),
            title: "Review".into(),
            start: 19 * 3_600_000,
            end: 24 * 3_600_000,
        }));
        assert_eq!(y.call_warnings().len(), 1);
        assert_eq!(y.snapshot().level, Level::Amber);
        y.set_now(20 * 3_600_000);
        assert!(y.call_warnings().is_empty());
        assert_eq!(y.snapshot().level, Level::Quiet);
    }

    #[test]
    fn time_left_from_the_drain() {
        let mut y = yard();
        y.bluez_reset(vec![mouse_bt(true)], on());
        y.upower_reset(vec![mouse_up(60, 2)]);
        y.base_station(Some("Arctis Nova Pro"));
        y.headset(Reading {
            linked: true,
            battery: Some(75),
            charging: false,
        });
        y.refresh(1);
        let mouse = "bt:df:53:2c:74:9a:18";
        assert_eq!(y.snapshot().lamp.as_deref(), Some(mouse));
        // The headset drains 12.5% an hour: 6 hours left, under a day's 8,
        // so it is amber and the lamp shows it though its percent is higher.
        let drain = |per_hour| crate::forecast::Drain {
            per_hour,
            hours: 100.0,
            in_use_per_hour: None,
        };
        y.set_drain(&crate::headset::device_id(), Some(drain(12.5)));
        y.set_drain(mouse, Some(drain(0.1)));
        let ch = y.refresh(2);
        assert_eq!(ch.len(), 2, "hours left is a change: {ch:?}");
        let s = y.snapshot();
        let h = s.device(&crate::headset::device_id()).unwrap();
        assert_eq!(h.hours_left, Some(6.0));
        assert_eq!(s.lamp.as_deref(), Some(h.id.as_str()));
        assert_eq!(s.level, Level::Amber);
        assert_eq!(s.device(mouse).unwrap().hours_left, Some(600.0));
        // Charging: no time left to show.
        y.headset(Reading {
            linked: true,
            battery: Some(75),
            charging: true,
        });
        y.refresh(3);
        let s = y.snapshot();
        assert_eq!(
            s.device(&crate::headset::device_id()).unwrap().hours_left,
            None
        );
        assert_eq!(s.lamp.as_deref(), Some(mouse));
    }

    #[test]
    fn lights_and_their_preset() {
        let mut y = yard();
        y.refresh(0);
        let s = y.snapshot();
        let lights: Vec<&Device> = s
            .devices
            .iter()
            .filter(|d| d.kind == Kind::Lights)
            .collect();
        assert_eq!(lights.len(), 2);
        assert_eq!(lights[0].name, "Left light");
        assert!(!lights[0].connected);
        assert_eq!(s.lights.reachable, 0);
        assert_eq!(s.lights.default_preset.as_deref(), Some("camera"));
        let on = |b| {
            Some(LightState {
                on: true,
                brightness: b,
                mireds: 312,
            })
        };
        y.light("left", on(36));
        y.light("right", on(11));
        let ch = y.refresh(1);
        assert_eq!(ch.len(), 2);
        let s = y.snapshot();
        assert!(s.lights.on);
        assert_eq!(s.lights.preset.as_deref(), Some("camera"));
        // The lights sort last, after everything with a battery.
        assert_eq!(s.devices.last().unwrap().kind, Kind::Lights);
        // A brightness change outside Coupler is a change, and drift from
        // the preset they were found on.
        y.light("left", on(52));
        assert_eq!(y.refresh(2).len(), 1);
        let l = y.snapshot().lights;
        assert_eq!(l.preset, None);
        assert_eq!(l.applied.as_deref(), Some("camera"));
        assert_eq!(l.drift.len(), 1);
        assert_eq!(l.drift[0].light, "left");
        assert_eq!(l.drift[0].name, "Left light");
        assert_eq!(l.drift[0].state.brightness, 52);
        // Put back: no drift.
        y.light("left", on(36));
        y.refresh(3);
        assert!(y.snapshot().lights.drift.is_empty());
        // Coupler set evening: now camera levels are drift.
        y.set_applied(Some("evening".into()));
        assert_eq!(y.snapshot().lights.drift.len(), 2);
    }

    #[test]
    fn config_changes_keep_what_is_known() {
        let mut y = yard();
        let st = Some(LightState {
            on: true,
            brightness: 36,
            mireds: 312,
        });
        y.light("left", st);
        let mut cfg = y.config().clone();
        cfg.light.truncate(1);
        y.set_config(cfg);
        assert_eq!(y.light_states(), vec![("left".to_string(), st)]);
    }

    #[test]
    fn phone_leases_claim_renew_reap_and_release() {
        use crate::phones::{Phone, PhoneState, PhoneTransport, PhonesState};
        let mut y = yard();
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:62250dlcq000se".into(),
                name: "Pixel 10 Pro XL".into(),
                serial: "62250DLCQ000SE".into(),
                state: PhoneState::Ready,
                reachable: true,
                transport: PhoneTransport::Wireless,
                ..Default::default()
            }],
            ..Default::default()
        });
        let (p, created) = y
            .claim_phone(
                "pixel",
                "agent-a",
                Some(100),
                Some(500),
                Some(60),
                1_000,
                |_, _| true,
            )
            .unwrap();
        assert!(created);
        let tok_a = p.locked_by.as_ref().unwrap().token;
        assert_eq!(p.locked_by.as_ref().unwrap().holder, "agent-a");

        // Same holder + pid renews cleanly without minting a new lease.
        let (p2, created2) = y
            .claim_phone(
                "pixel",
                "agent-a",
                Some(100),
                Some(500),
                Some(120),
                2_000,
                |_, _| true,
            )
            .unwrap();
        assert!(!created2);
        assert_eq!(p2.locked_by.as_ref().unwrap().expires_ms, Some(122_000));
        assert_eq!(p2.locked_by.as_ref().unwrap().token, tok_a);

        // Other holder is rejected while alive.
        let err = y
            .claim_phone(
                "pixel",
                "agent-b",
                Some(200),
                Some(600),
                None,
                3_000,
                |_, _| true,
            )
            .unwrap_err();
        assert!(err.contains("agent-a"), "{err}");

        // Release without holder or force fails (S4).
        assert!(y.release_phone("pixel", None, None, false).is_err());
        // Wrong holder cannot release without force.
        assert!(
            y.release_phone("pixel", Some("agent-b"), None, false)
                .is_err()
        );

        // Background probe preserves the active lease.
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:62250dlcq000se".into(),
                name: "Pixel 10 Pro XL".into(),
                serial: "62250DLCQ000SE".into(),
                state: PhoneState::Ready,
                reachable: true,
                transport: PhoneTransport::Wireless,
                battery_percent: Some(84),
                ..Default::default()
            }],
            ..Default::default()
        });
        assert_eq!(
            y.phones().phones[0].locked_by.as_ref().unwrap().holder,
            "agent-a"
        );

        // PID reuse (mismatched start ticks) lets a new holder claim (S16).
        let (p3, created3) = y
            .claim_phone(
                "pixel",
                "agent-b",
                Some(200),
                Some(700),
                Some(10),
                4_000,
                |pid, start| !(pid == 100 && start == Some(500)),
            )
            .unwrap();
        assert!(created3);
        let tok_b = p3.locked_by.as_ref().unwrap().token;
        assert_ne!(tok_a, tok_b);
        assert_eq!(p3.locked_by.as_ref().unwrap().holder, "agent-b");

        // Stale token cannot release a newer lease even with matching holder (S12).
        assert!(y.reap_phone_leases(15_000, |_, _| true));
        assert!(y.phones().phones[0].locked_by.is_none());
        let (p4, _) = y
            .claim_phone(
                "pixel",
                "agent-b",
                Some(201),
                Some(800),
                None,
                16_000,
                |_, _| true,
            )
            .unwrap();
        assert!(
            y.release_phone("pixel", Some("agent-b"), Some(tok_b), false)
                .is_err()
        );
        let tok_b2 = p4.locked_by.as_ref().unwrap().token;
        y.release_phone("pixel", Some("agent-b"), Some(tok_b2), false)
            .unwrap();

        // Manual claim (pid=None) allows `phone run` with same holder without overwriting PID (S1).
        let (manual, m_created) = y
            .claim_phone("pixel", "job-a", None, None, Some(600), 20_000, |_, _| true)
            .unwrap();
        assert!(m_created);
        let manual_tok = manual.locked_by.as_ref().unwrap().token;
        let (borrowed, b_created) = y
            .claim_phone(
                "pixel",
                "job-a",
                Some(300),
                Some(900),
                Some(60),
                21_000,
                |_, _| true,
            )
            .unwrap();
        assert!(!b_created);
        assert_eq!(borrowed.locked_by.as_ref().unwrap().pid, None);
        assert_eq!(borrowed.locked_by.as_ref().unwrap().token, manual_tok);

        // Concurrent `run` with a different live PID under same holder is rejected.
        y.release_phone("pixel", Some("job-a"), None, false)
            .unwrap();
        y.claim_phone(
            "pixel",
            "job-a",
            Some(300),
            Some(900),
            None,
            22_000,
            |_, _| true,
        )
        .unwrap();
        assert!(
            y.claim_phone(
                "pixel",
                "job-a",
                Some(301),
                Some(901),
                None,
                23_000,
                |_, _| true
            )
            .is_err()
        );

        // Unconfigured phone unplugged can still be force-released by name/serial (S5).
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![],
            ..Default::default()
        });
        let orphaned = y.release_phone("pixel", None, None, true).unwrap();
        assert!(orphaned.removed);
        assert!(y.phone_leases().is_empty());

        // Borrowing a manual TTL lease with `phone run` (no --ttl) preserves its TTL (N1).
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:p8".into(),
                name: "Pixel 8".into(),
                serial: "P8SER".into(),
                state: PhoneState::Ready,
                reachable: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        let (ttl_claim, _) = y
            .claim_phone("Pixel 8", "job-a", None, None, Some(600), 30_000, |_, _| {
                true
            })
            .unwrap();
        assert_eq!(
            ttl_claim.locked_by.as_ref().unwrap().expires_ms,
            Some(630_000)
        );
        let (ttl_borrow, b2_created) = y
            .claim_phone(
                "Pixel 8",
                "job-a",
                Some(400),
                Some(1_000),
                None,
                31_000,
                |_, _| true,
            )
            .unwrap();
        assert!(!b2_created);
        assert_eq!(
            ttl_borrow.locked_by.as_ref().unwrap().expires_ms,
            Some(630_000)
        );
        assert_eq!(ttl_borrow.locked_by.as_ref().unwrap().pid, None);

        // Exact lease match beats substring match on a connected phone (N2).
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:p8pro".into(),
                name: "Pixel 8 Pro".into(),
                serial: "P8PROSER".into(),
                state: PhoneState::Ready,
                reachable: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        let err_unheld = y
            .release_phone("Pixel 8 Pro", Some("job-a"), None, false)
            .unwrap_err();
        assert!(err_unheld.contains("not held"), "{err_unheld}");
        assert_eq!(y.phone_leases().len(), 1);
        let rel = y
            .release_phone("Pixel 8", Some("job-a"), None, false)
            .unwrap();
        assert!(rel.removed);
        assert_eq!(rel.id, "phone:p8");
        assert!(y.phone_leases().is_empty());

        // Borrowed manual TTL lease expires on schedule.
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:p8".into(),
                name: "Pixel 8".into(),
                serial: "P8SER".into(),
                state: PhoneState::Ready,
                reachable: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        y.claim_phone("Pixel 8", "job-a", None, None, Some(10), 40_000, |_, _| {
            true
        })
        .unwrap();
        y.claim_phone(
            "Pixel 8",
            "job-a",
            Some(401),
            Some(1_001),
            None,
            41_000,
            |_, _| true,
        )
        .unwrap();
        assert!(y.reap_phone_leases(50_000, |_, _| true));
        assert!(y.phone_leases().is_empty());

        // R1: lease migrates when an unprobed ip:port phone learns its hardware serial,
        // blocks a second claim on the new id, and still releases by the old id/token.
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:192.168.1.5:5555".into(),
                name: "192.168.1.5:5555".into(),
                serial: "192.168.1.5:5555".into(),
                hardware_serial: None,
                state: PhoneState::Ready,
                reachable: true,
                transport: PhoneTransport::Wireless,
                endpoint: Some("192.168.1.5:5555".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        let (claimed, _) = y
            .claim_phone(
                "192.168.1.5:5555",
                "agent-a",
                Some(500),
                Some(2_000),
                None,
                60_000,
                |_, _| true,
            )
            .unwrap();
        let tok_mig = claimed.locked_by.as_ref().unwrap().token;
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:aaa".into(),
                name: "Phone A".into(),
                serial: "192.168.1.5:5555".into(),
                hardware_serial: Some("AAA".into()),
                state: PhoneState::Ready,
                reachable: true,
                transport: PhoneTransport::Wireless,
                endpoint: Some("192.168.1.5:5555".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        assert_eq!(
            y.phones().phones[0].locked_by.as_ref().unwrap().holder,
            "agent-a"
        );
        let err_b = y
            .claim_phone(
                "phone:aaa",
                "agent-b",
                Some(501),
                Some(2_001),
                None,
                61_000,
                |_, _| true,
            )
            .unwrap_err();
        assert!(err_b.contains("agent-a"), "{err_b}");
        // Release using old id with token (LeaseGuard path) works.
        y.release_phone(
            "phone:192.168.1.5:5555",
            Some("agent-a"),
            Some(tok_mig),
            false,
        )
        .unwrap();
        assert!(y.phone_leases().is_empty());

        // Release using old id without token also works via phone_lease_aliases.
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:192.168.1.5:5555".into(),
                name: "192.168.1.5:5555".into(),
                serial: "192.168.1.5:5555".into(),
                hardware_serial: None,
                state: PhoneState::Ready,
                reachable: true,
                transport: PhoneTransport::Wireless,
                endpoint: Some("192.168.1.5:5555".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        y.claim_phone(
            "192.168.1.5:5555",
            "agent-a",
            None,
            None,
            Some(60),
            62_000,
            |_, _| true,
        )
        .unwrap();
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:aaa".into(),
                name: "Phone A".into(),
                serial: "192.168.1.5:5555".into(),
                hardware_serial: Some("AAA".into()),
                state: PhoneState::Ready,
                reachable: true,
                transport: PhoneTransport::Wireless,
                endpoint: Some("192.168.1.5:5555".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        y.release_phone("phone:192.168.1.5:5555", Some("agent-a"), None, false)
            .unwrap();
        assert!(y.phone_leases().is_empty());

        // DHCP reuse (different known hardware serial on same IP) never migrates a lease.
        y.claim_phone(
            "phone:aaa",
            "agent-a",
            None,
            None,
            Some(60),
            63_000,
            |_, _| true,
        )
        .unwrap();
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:bbb".into(),
                name: "Phone B".into(),
                serial: "192.168.1.5:5555".into(),
                hardware_serial: Some("BBB".into()),
                state: PhoneState::Ready,
                reachable: true,
                transport: PhoneTransport::Wireless,
                endpoint: Some("192.168.1.5:5555".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        assert!(y.phones().phones[0].locked_by.is_none());
        assert!(y.phone_leases().contains_key("phone:aaa"));
        y.release_phone("phone:aaa", None, None, true).unwrap();

        // If the new id already has a lease, migration keeps the new id's lease intact.
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![
                Phone {
                    id: "phone:192.168.1.6:5555".into(),
                    name: "192.168.1.6:5555".into(),
                    serial: "192.168.1.6:5555".into(),
                    hardware_serial: None,
                    state: PhoneState::Ready,
                    reachable: true,
                    endpoint: Some("192.168.1.6:5555".into()),
                    ..Default::default()
                },
                Phone {
                    id: "phone:ccc".into(),
                    name: "Phone C".into(),
                    serial: "CCC".into(),
                    hardware_serial: Some("CCC".into()),
                    state: PhoneState::Ready,
                    reachable: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        y.claim_phone(
            "phone:192.168.1.6:5555",
            "agent-old",
            None,
            None,
            None,
            64_000,
            |_, _| true,
        )
        .unwrap();
        y.claim_phone(
            "phone:ccc",
            "agent-new",
            None,
            None,
            None,
            65_000,
            |_, _| true,
        )
        .unwrap();
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:ccc".into(),
                name: "Phone C".into(),
                serial: "CCC".into(),
                hardware_serial: Some("CCC".into()),
                state: PhoneState::Ready,
                reachable: true,
                endpoint: Some("192.168.1.6:5555".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        assert_eq!(
            y.phone_leases().get("phone:ccc").unwrap().holder,
            "agent-new"
        );
        y.release_phone("phone:ccc", None, None, true).unwrap();
        y.release_phone("phone:192.168.1.6:5555", None, None, true)
            .unwrap();

        // R5: connected phone at a reused address wins over a stale lease serial.
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![Phone {
                id: "phone:aaa".into(),
                name: "Phone A".into(),
                serial: "192.168.1.5:5555".into(),
                hardware_serial: Some("AAA".into()),
                state: PhoneState::Ready,
                reachable: true,
                transport: PhoneTransport::Wireless,
                endpoint: Some("192.168.1.5:5555".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        y.claim_phone("phone:aaa", "a", None, None, None, 66_000, |_, _| true)
            .unwrap();
        y.set_phones(PhonesState {
            enabled: true,
            phones: vec![
                Phone {
                    id: "phone:aaa".into(),
                    name: "Phone A".into(),
                    serial: "AAA".into(),
                    hardware_serial: Some("AAA".into()),
                    state: PhoneState::Ready,
                    reachable: true,
                    transport: PhoneTransport::Usb,
                    ..Default::default()
                },
                Phone {
                    id: "phone:bbb".into(),
                    name: "Phone B".into(),
                    serial: "192.168.1.5:5555".into(),
                    hardware_serial: Some("BBB".into()),
                    state: PhoneState::Ready,
                    reachable: true,
                    transport: PhoneTransport::Wireless,
                    endpoint: Some("192.168.1.5:5555".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        // If B is unleased, releasing the reused address reports "not held" and keeps A.
        let err_r5 = y
            .release_phone("192.168.1.5:5555", Some("a"), None, false)
            .unwrap_err();
        assert!(err_r5.contains("not held"), "{err_r5}");
        assert!(y.phone_leases().contains_key("phone:aaa"));
        // If B is leased, releasing the reused address releases B cleanly.
        y.claim_phone("phone:bbb", "b", None, None, None, 67_000, |_, _| true)
            .unwrap();
        let rel_b = y
            .release_phone("192.168.1.5:5555", Some("b"), None, false)
            .unwrap();
        assert_eq!(rel_b.id, "phone:bbb");
        assert!(y.phone_leases().contains_key("phone:aaa"));
        y.release_phone("phone:aaa", Some("a"), None, false)
            .unwrap();
    }

    #[test]
    fn lease_follows_phone_across_address_only_gaps_blips_and_folds() {
        use crate::config::PhoneConfig;
        use crate::phones::{
            DeviceProbe, MdnsService, PhoneState, PhonesState, RawAdbDevice, merge_phones,
        };

        struct Harness {
            y: Yard,
            cfg: Vec<PhoneConfig>,
            known: BTreeMap<String, String>,
            t: u64,
        }
        impl Harness {
            fn new(cfg: Vec<PhoneConfig>) -> Self {
                Self {
                    y: Yard::new(Config::default()),
                    cfg,
                    known: BTreeMap::new(),
                    t: 1_000,
                }
            }
            fn poll(&mut self, rows: &[(&str, PhoneState, Option<&str>)], mdns: &[(&str, &str)]) {
                self.t += 15_000;
                let raw: Vec<_> = rows
                    .iter()
                    .map(|r| RawAdbDevice {
                        serial: r.0.into(),
                        state: r.1,
                        model: Some("Pixel 10".into()),
                        ..Default::default()
                    })
                    .collect();
                let probes = rows
                    .iter()
                    .filter_map(|r| {
                        r.2.map(|s| {
                            (
                                r.0.to_string(),
                                DeviceProbe {
                                    serialno: Some(s.into()),
                                    ..Default::default()
                                },
                            )
                        })
                    })
                    .collect();
                let mdns: Vec<_> = mdns
                    .iter()
                    .map(|m| MdnsService {
                        instance: m.0.into(),
                        reg_type: "_adb-tls-connect._tcp".into(),
                        endpoint: m.1.into(),
                    })
                    .collect();
                let prev = self.y.phones().phones.clone();
                let leases = self.y.phone_leases().clone();
                let phones = merge_phones(
                    &self.cfg,
                    &raw,
                    &mdns,
                    &probes,
                    &leases,
                    &prev,
                    &mut self.known,
                    self.t,
                );
                self.y.set_phones(PhonesState {
                    enabled: true,
                    phones,
                    ..Default::default()
                });
            }
            fn failed_listing(&mut self) {
                let prev = self.y.phones().phones.clone();
                let leases = self.y.phone_leases().clone();
                let phones = merge_phones(
                    &self.cfg,
                    &[],
                    &[],
                    &BTreeMap::new(),
                    &leases,
                    &prev,
                    &mut BTreeMap::new(),
                    self.t,
                );
                self.y.set_phones(PhonesState {
                    enabled: true,
                    phones,
                    ..Default::default()
                });
            }
            fn claim(
                &mut self,
                q: &str,
                who: &str,
            ) -> Result<(crate::phones::Phone, bool), String> {
                self.y
                    .claim_phone(q, who, None, None, None, self.t, |_, _| true)
            }
        }

        let addr_cfg = || {
            vec![PhoneConfig {
                name: "Pixel".into(),
                address: Some("10.0.0.5".into()),
                ..Default::default()
            }]
        };

        // T1a: address-only [[phone]] moving from Wi-Fi to USB keeps its lease
        // even when addressed by its configured name (U1).
        let mut h = Harness::new(addr_cfg());
        h.poll(&[("10.0.0.5:5555", PhoneState::Ready, Some("HW1"))], &[]);
        h.claim("pixel", "a").unwrap();
        h.poll(&[("HW1", PhoneState::Ready, Some("HW1"))], &[]);
        assert!(h.claim("HW1", "b").is_err());
        assert!(h.claim("Pixel", "b").is_err());
        let (renewed, renewed_created) = h.claim("Pixel", "a").unwrap();
        assert!(!renewed_created);
        assert_eq!(renewed.id, "phone:hw1");
        assert_eq!(h.y.phone_leases().len(), 1);
        // Back to Wi-Fi moves lease back to phone:pixel.
        h.poll(&[("10.0.0.5:5555", PhoneState::Ready, Some("HW1"))], &[]);
        assert!(h.y.phone_leases().contains_key("phone:pixel"));
        assert_eq!(h.y.phone_leases().len(), 1);
        // Back to USB then unplugged completely: Pixel still blocks b and lets a release.
        h.poll(&[("HW1", PhoneState::Ready, Some("HW1"))], &[]);
        h.poll(&[], &[]);
        assert!(h.claim("Pixel", "b").is_err());
        h.y.release_phone("Pixel", Some("a"), None, false).unwrap();
        assert!(h.y.phone_leases().is_empty());

        // T1b: address-only [[phone]] bouncing USB -> Wi-Fi -> USB keeps its lease
        // without leaving self-aliases.
        let mut h = Harness::new(addr_cfg());
        h.poll(&[("HW1", PhoneState::Ready, Some("HW1"))], &[]);
        h.claim("HW1", "a").unwrap();
        h.poll(&[("10.0.0.5:5555", PhoneState::Ready, Some("HW1"))], &[]);
        h.poll(&[("HW1", PhoneState::Ready, Some("HW1"))], &[]);
        assert!(h.claim("HW1", "b").is_err());
        assert!(
            h.y.phone_lease_aliases
                .get("phone:hw1")
                .is_none_or(|al| !al.iter().any(|a| a.eq_ignore_ascii_case("phone:hw1")))
        );

        // T2: failed listing before an unprobed ip:port phone learns its serial.
        let mut h = Harness::new(vec![]);
        h.poll(&[("10.0.0.5:5555", PhoneState::Ready, None)], &[]);
        h.claim("10.0.0.5:5555", "a").unwrap();
        h.failed_listing();
        h.poll(&[("10.0.0.5:5555", PhoneState::Ready, Some("HW1"))], &[]);
        assert!(h.claim("10.0.0.5:5555", "b").is_err());

        // T3: brief absence followed by unprobed return blocks duplicate claim;
        // once a fresh probe reports HW2 (DHCP reuse), claiming HW2 succeeds.
        let mut h = Harness::new(vec![]);
        h.poll(&[("10.0.0.5:5555", PhoneState::Ready, Some("HW1"))], &[]);
        h.claim("10.0.0.5:5555", "a").unwrap();
        h.poll(&[], &[]);
        h.poll(&[("10.0.0.5:5555", PhoneState::Ready, None)], &[]);
        assert!(h.claim("10.0.0.5:5555", "b").is_err());
        h.poll(&[("10.0.0.5:5555", PhoneState::Ready, Some("HW2"))], &[]);
        assert!(h.claim("HW2", "b").is_ok());

        // T4: mDNS TLS row + unprobed ip:5555 row folding together still migrates lease.
        let mut h = Harness::new(vec![]);
        let tls = "adb-HW1-abc._adb-tls-connect._tcp";
        let m = [("adb-HW1-abc", "10.0.0.5:41111")];
        h.poll(
            &[
                (tls, PhoneState::Ready, Some("HW1")),
                ("10.0.0.5:5555", PhoneState::Ready, None),
            ],
            &m,
        );
        h.claim("10.0.0.5:5555", "a").unwrap();
        h.poll(
            &[
                (tls, PhoneState::Ready, Some("HW1")),
                ("10.0.0.5:5555", PhoneState::Ready, Some("HW1")),
            ],
            &m,
        );
        assert!(h.claim("HW1", "b").is_err());
    }

    #[test]
    fn deck_merges_and_drives_lamp_until_removed() {
        let mut y = Yard::new(Config::default());
        y.refresh(1);
        assert!(!y.devices().iter().any(|d| d.kind == Kind::Deck));

        let deck_cfg = Config::parse("[deck]\npeer = \"deck\"\n").unwrap();
        y.set_config(deck_cfg);
        y.refresh(2);
        let d = y.snapshot().device("yard:deck").unwrap().clone();
        assert_eq!(d.kind, Kind::Deck);
        assert_eq!(d.via, Via::Switchyard);
        assert_eq!(d.name, "Steam Deck");
        assert!(!d.connected);
        assert_eq!(d.battery_percent, None);
        assert_eq!(d.charging, None);

        y.set_deck(Some(crate::deck::DeckReading {
            connected: true,
            battery_percent: Some(18),
            charging: Some(false),
        }));
        y.refresh(3);
        let s = y.snapshot();
        let d = s.device("yard:deck").unwrap();
        assert!(d.connected);
        assert_eq!(d.battery_percent, Some(18));
        assert_eq!(d.charging, Some(false));
        assert_eq!(s.lamp.as_deref(), Some("yard:deck"));
        assert_eq!(s.level, Level::Amber);

        y.set_deck(Some(crate::deck::DeckReading {
            connected: true,
            battery_percent: Some(8),
            charging: Some(false),
        }));
        y.refresh(4);
        assert_eq!(y.snapshot().level, Level::Red);

        y.set_deck(Some(crate::deck::DeckReading {
            connected: true,
            battery_percent: Some(8),
            charging: Some(true),
        }));
        y.refresh(5);
        assert_eq!(y.snapshot().level, Level::Frost);

        y.set_deck(Some(crate::deck::DeckReading {
            connected: false,
            battery_percent: Some(99),
            charging: Some(true),
        }));
        y.refresh(6);
        let d = y.snapshot().device("yard:deck").unwrap().clone();
        assert!(!d.connected);
        assert_eq!(d.battery_percent, None);
        assert_eq!(d.charging, None);

        y.set_config(Config::default());
        let changes = y.refresh(7);
        assert!(
            changes
                .iter()
                .any(|c| c.device.id == "yard:deck" && c.removed),
            "{changes:?}"
        );
        assert!(y.snapshot().device("yard:deck").is_none());
    }
}
