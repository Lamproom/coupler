//! The daemon: the socket the bar, the drawer, the CLI and other programs
//! use, and the threads around the yard (`coupler_core::yard`), which holds
//! every rule about what a device is.
//!
//! - Sources report into the yard under one lock ([`update`]); a change
//!   goes out to the subscribers at once (bar lines, drawer snapshots,
//!   `coupler watch` lines) and to the store thread.
//! - `system`: BlueZ and UPower signals. `hid`: the headset's base station.
//!   `lights`: the key lights. `tuning`: the headset's sidetone and EQ. A
//!   config watch rereads the config.
//! - The drawer process (`coupler-board`) is started when it is first
//!   needed.

use anyhow::Result;
use coupler_core::config::Config;
use coupler_core::headset::{self, Tuning};
use coupler_core::protocol::{
    Event, HEADSET_WAIT, HeadsetAction, Lamp, Reply, Request, Session, SubKind,
};
use coupler_core::store::Store;
use coupler_core::transport::{Listener, Stream};
use coupler_core::yard::{Change, Yard};
use coupler_core::{now_ms, paths};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Wakes parked `follow` threads when config reloads.
pub struct FollowSignal {
    mu: Mutex<u64>,
    cv: Condvar,
}

impl FollowSignal {
    fn new() -> Self {
        Self {
            mu: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    pub fn generation(&self) -> u64 {
        *self.mu.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn notify(&self) {
        let mut g = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        *g += 1;
        self.cv.notify_all();
    }

    pub fn wait_changed(&self, seen: u64) {
        let g = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.cv.wait_while(g, |cur| *cur == seen));
    }

    pub fn wait_changed_timeout(&self, seen: u64, timeout: Duration) {
        let g = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.cv.wait_timeout_while(g, timeout, |cur| *cur == seen);
    }
}

pub struct State {
    pub yard: Yard,
    bars: Vec<(Sub, Lamp, String)>,
    boards: Vec<Sub>,
    /// The last Snapshot event line broadcast to `boards`.
    last_board: String,
    watches: Vec<Sub>,
    /// The last Public value emitted for each device to `watches`.
    last_watches: HashMap<String, coupler_core::model::Public>,
    /// Subscribers for `coupler watch --json --kind volume`.
    volume_watches: Vec<Sub>,
    /// The last PublicVolume emitted for each volume id.
    last_volume_watches: HashMap<String, coupler_core::drives::PublicVolume>,
    /// Subscribers for `coupler watch --json --kind phone`.
    phone_watches: Vec<Sub>,
    /// The last Phone emitted for each phone id.
    last_phone_watches: HashMap<String, coupler_core::phones::Phone>,
    /// A show the drawer has not received yet because it is still starting.
    pending: Option<Event>,
    board_started: Option<Instant>,
    /// The session the last click came from, to start the drawer in.
    session: Option<Session>,
    next_sub: u64,
    /// The Pair tab's state as last sent.
    pairing: coupler_core::model::Pairing,
    /// Last adapter health broadcast when no device changed.
    adapter: Option<coupler_core::model::AdapterHealth>,
    /// Last removable-volume state broadcast when no device changed.
    volumes: Vec<coupler_core::drives::Volume>,
    /// Last session-lock state broadcast.
    session_locked: bool,
    /// Last unlock prompt broadcast.
    unlock_prompt: Option<coupler_core::drives::UnlockPrompt>,
    /// Last doorway mat state broadcast.
    mat: coupler_core::mm700::MatState,
    /// Last camera state broadcast.
    camera: coupler_core::camera::CameraState,
    /// Last active scene name broadcast.
    active_scene: Option<String>,
    /// Last scene step results broadcast.
    scene_results: Vec<coupler_core::model::SceneStepResult>,
    /// Last active follow triggers broadcast.
    active_triggers: Vec<String>,
    /// Last Android phone state broadcast when no device changed.
    phones: coupler_core::phones::PhonesState,
    /// An [`update_soon`] is waiting to be sent.
    soon: bool,
    /// Whether the drawer is currently open (gates Telegraph pairing prompts).
    board_visible: bool,
}

impl State {
    pub fn board_visible(&self) -> bool {
        self.board_visible
    }

    pub fn session(&self) -> Option<Session> {
        self.session.clone()
    }
}

pub struct Daemon {
    state: Mutex<State>,
    store: mpsc::Sender<StoreOp>,
    lights: mpsc::Sender<crate::lights::Cmd>,
    tuning: mpsc::Sender<crate::tuning::Cmd>,
    mat: mpsc::Sender<crate::mm700::Cmd>,
    camera: mpsc::Sender<crate::camera::Cmd>,
    phones: mpsc::Sender<crate::phones::Cmd>,
    deck: mpsc::Sender<crate::deck::Cmd>,
    pub follow: FollowSignal,
    /// Starts `coupler-board`; off in tests (`COUPLER_NO_BOARD=1`).
    board: bool,
}

pub type Shared = Arc<Daemon>;

impl Daemon {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Asks the lights thread to carry out `action`, without waiting.
    pub fn lights_cmd(&self, action: coupler_core::protocol::LightAction) {
        let (tx, _rx) = mpsc::channel();
        let _ = self.lights.send(crate::lights::Cmd::Apply(action, tx));
    }

    /// Asks the lights thread to carry out `action`, reporting back on `tx`.
    pub fn lights_apply(
        &self,
        action: coupler_core::protocol::LightAction,
        tx: mpsc::Sender<Result<String, String>>,
    ) {
        let _ = self.lights.send(crate::lights::Cmd::Apply(action, tx));
    }

    /// Forwards active follow triggers to the MM700 doorway mat thread.
    pub fn mat_triggers(&self, triggers: std::collections::BTreeSet<String>) {
        let _ = self.mat.send(crate::mm700::Cmd::Triggers(triggers));
    }

    /// Applies an MM700 action and waits for confirmation.
    pub fn mat_apply(
        &self,
        action: coupler_core::mm700::MatAction,
        timeout: Duration,
    ) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        let _ = self.mat.send(crate::mm700::Cmd::Action(action, tx));
        rx.recv_timeout(timeout)
            .unwrap_or_else(|_| Err("the doorway mat did not answer in time".into()))
    }

    /// Applies a V4L2 camera action and waits for confirmation.
    pub fn camera_apply(
        &self,
        action: coupler_core::camera::CameraAction,
        timeout: Duration,
    ) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        let _ = self.camera.send(crate::camera::Cmd::Apply(action, tx));
        rx.recv_timeout(timeout)
            .unwrap_or_else(|_| Err("the camera did not answer in time".into()))
    }

    /// Has the store keep what was set on the headset.
    pub fn keep_tuning(&self, t: Tuning) {
        let _ = self.store.send(StoreOp::Tuning(t));
    }
}

enum StoreOp {
    Changes(Vec<Change>, u64),
    Tuning(Tuning),
}

fn send_line(s: &mut Stream, line: &str) -> bool {
    s.write_all(line.as_bytes())
        .and_then(|_| s.write_all(b"\n"))
        .and_then(|_| s.flush())
        .is_ok()
}

/// Lines a subscriber may fall behind by before it counts as stuck.
const SUB_QUEUE: usize = 256;

/// A subscription, written by its own thread, so a reader that stops
/// reading never holds up the lock.
struct Sub {
    id: u64,
    tx: mpsc::SyncSender<String>,
}

impl Sub {
    fn new(id: u64, mut s: Stream) -> Sub {
        let (tx, rx) = mpsc::sync_channel::<String>(SUB_QUEUE);
        std::thread::spawn(move || {
            for line in rx {
                if !send_line(&mut s, &line) {
                    break;
                }
            }
            let _ = s.shutdown(std::net::Shutdown::Both);
        });
        Sub { id, tx }
    }

    fn send(&self, line: &str) -> bool {
        self.tx.try_send(line.to_string()).is_ok()
    }
}

fn broadcast(subs: &mut Vec<Sub>, line: &str) -> usize {
    subs.retain(|s| s.send(line));
    subs.len()
}

/// Sends a snapshot event line to `boards` only when it differs from the last
/// one broadcast. Clears the cached line when no board is connected.
fn broadcast_board(st: &mut State, line: &str) -> bool {
    if st.boards.is_empty() {
        st.last_board.clear();
        return false;
    }
    if st.last_board == line {
        return false;
    }
    if broadcast(&mut st.boards, line) > 0 {
        st.last_board.clear();
        st.last_board.push_str(line);
        true
    } else {
        st.last_board.clear();
        false
    }
}

/// Sends each device's public JSON to `watches` only when `Device::public()`
/// actually changed.
fn emit_watches(st: &mut State, changes: &[Change]) {
    if st.watches.is_empty() {
        st.last_watches.clear();
        return;
    }
    for c in changes {
        let mut public = c.device.public();
        public.removed = c.removed;
        if st.last_watches.get(&c.device.id) == Some(&public) {
            continue;
        }
        let line = serde_json::to_string(&public).unwrap_or_default();
        if broadcast(&mut st.watches, &line) == 0 {
            st.last_watches.clear();
            return;
        }
        if c.removed {
            st.last_watches.remove(&c.device.id);
        } else {
            st.last_watches.insert(c.device.id.clone(), public);
        }
    }
}

/// Emits changed `PublicVolume` entries to `watch-volumes` subscribers.
fn emit_volume_watches(st: &mut State) {
    if st.volume_watches.is_empty() {
        st.last_volume_watches.clear();
        return;
    }
    let current: Vec<coupler_core::drives::PublicVolume> = st
        .yard
        .volumes()
        .iter()
        .map(coupler_core::drives::Volume::public)
        .collect();
    let live_ids: std::collections::HashSet<&str> = current.iter().map(|v| v.id.as_str()).collect();
    let removed: Vec<String> = st
        .last_volume_watches
        .keys()
        .filter(|id| !live_ids.contains(id.as_str()))
        .cloned()
        .collect();
    for id in removed {
        if let Some(mut gone) = st.last_volume_watches.remove(&id) {
            gone.mount_point = None;
            gone.state = coupler_core::drives::VolumeState::Unmounted;
            gone.removed = true;
            let line = serde_json::to_string(&gone).unwrap_or_default();
            if broadcast(&mut st.volume_watches, &line) == 0 {
                st.last_volume_watches.clear();
                return;
            }
        }
    }
    for v in current {
        if st.last_volume_watches.get(&v.id) == Some(&v) {
            continue;
        }
        let line = serde_json::to_string(&v).unwrap_or_default();
        if broadcast(&mut st.volume_watches, &line) == 0 {
            st.last_volume_watches.clear();
            return;
        }
        st.last_volume_watches.insert(v.id.clone(), v);
    }
}

/// Emits changed `Phone` entries to `phone_watches` subscribers.
fn emit_phone_watches(st: &mut State) {
    if st.phone_watches.is_empty() {
        st.last_phone_watches.clear();
        return;
    }
    let current = st.yard.phones().phones.clone();
    let live_ids: std::collections::HashSet<&str> = current.iter().map(|p| p.id.as_str()).collect();
    let removed: Vec<String> = st
        .last_phone_watches
        .keys()
        .filter(|id| !live_ids.contains(id.as_str()))
        .cloned()
        .collect();
    for id in removed {
        if let Some(mut gone) = st.last_phone_watches.remove(&id) {
            gone.state = coupler_core::phones::PhoneState::Missing;
            gone.reachable = false;
            gone.locked_by = None;
            gone.removed = true;
            let line = serde_json::to_string(&gone).unwrap_or_default();
            if broadcast(&mut st.phone_watches, &line) == 0 {
                st.last_phone_watches.clear();
                return;
            }
        }
    }
    for p in current {
        if st.last_phone_watches.get(&p.id) == Some(&p) {
            continue;
        }
        let line = serde_json::to_string(&p).unwrap_or_default();
        if broadcast(&mut st.phone_watches, &line) == 0 {
            st.last_phone_watches.clear();
            return;
        }
        st.last_phone_watches.insert(p.id.clone(), p);
    }
}

fn event_line(e: &Event) -> String {
    serde_json::to_string(e).unwrap_or_default()
}

fn bar_line(st: &State, lamp: Lamp) -> String {
    serde_json::to_string(&coupler_core::bar::line(
        &st.yard.snapshot(),
        lamp,
        &st.yard.config().bar,
    ))
    .unwrap_or_default()
}

/// How long [`update_soon`] gathers changes for.
const SOON: Duration = Duration::from_secs(1);

/// Changes the yard now and hands it on within a second, together with
/// whatever else came in meanwhile: for changes that come many at a time and
/// that nobody waits for.
pub fn update_soon(d: &Shared, f: impl FnOnce(&mut Yard)) {
    let mut st = d.lock();
    f(&mut st.yard);
    if std::mem::replace(&mut st.soon, true) {
        return;
    }
    drop(st);
    let d = d.clone();
    std::thread::spawn(move || {
        std::thread::sleep(SOON);
        d.lock().soon = false;
        update(&d, |_| {});
    });
}

/// Changes the yard and hands on what changed: to the store, the watchers,
/// the bars and the drawer. Every source goes through here.
pub fn update(d: &Shared, f: impl FnOnce(&mut Yard)) {
    let mut st = d.lock();
    f(&mut st.yard);
    let now = now_ms();
    let changes = st.yard.refresh(now);
    if changes.is_empty() {
        // Nothing listed changed, but nearby devices, pairing prompts,
        // adapter health, removable drives, lock state, unlock prompt, mat,
        // camera, scenes, or active triggers may have.
        let pairing = st.yard.pairing();
        let adapter = st.yard.adapter_health().cloned();
        let volumes = st.yard.volumes().to_vec();
        let session_locked = st.yard.session_locked();
        let unlock_prompt = st.yard.unlock_prompt().cloned();
        let mat = st.yard.mat().clone();
        let camera = st.yard.camera().clone();
        let active_scene = st.yard.active_scene().map(String::from);
        let scene_results = st.yard.scene_results().to_vec();
        let active_triggers = st.yard.active_triggers().to_vec();
        let phones = st.yard.phones().clone();
        let pairing_changed = pairing != st.pairing;
        let adapter_changed = adapter != st.adapter;
        let volumes_changed = volumes != st.volumes;
        let lock_changed = session_locked != st.session_locked;
        let prompt_changed = unlock_prompt != st.unlock_prompt;
        let phones_changed = phones != st.phones;
        let rig_changed = mat != st.mat
            || camera != st.camera
            || active_scene != st.active_scene
            || scene_results != st.scene_results
            || active_triggers != st.active_triggers;
        if pairing_changed
            || adapter_changed
            || volumes_changed
            || lock_changed
            || prompt_changed
            || phones_changed
            || rig_changed
        {
            st.pairing = pairing;
            st.adapter = adapter;
            st.volumes = volumes;
            st.session_locked = session_locked;
            st.unlock_prompt = unlock_prompt;
            st.mat = mat;
            st.camera = camera;
            st.active_scene = active_scene;
            st.scene_results = scene_results;
            st.active_triggers = active_triggers;
            st.phones = phones;
            if volumes_changed {
                emit_volume_watches(&mut st);
            }
            if phones_changed {
                emit_phone_watches(&mut st);
            }
            refresh(&mut st);
        }
        return;
    }
    st.pairing = st.yard.pairing();
    st.adapter = st.yard.adapter_health().cloned();
    st.volumes = st.yard.volumes().to_vec();
    st.session_locked = st.yard.session_locked();
    st.unlock_prompt = st.yard.unlock_prompt().cloned();
    st.mat = st.yard.mat().clone();
    st.camera = st.yard.camera().clone();
    st.active_scene = st.yard.active_scene().map(String::from);
    st.scene_results = st.yard.scene_results().to_vec();
    st.active_triggers = st.yard.active_triggers().to_vec();
    st.phones = st.yard.phones().clone();
    emit_watches(&mut st, &changes);
    emit_volume_watches(&mut st);
    emit_phone_watches(&mut st);
    refresh(&mut st);
    let _ = d.store.send(StoreOp::Changes(changes, now));
}

/// Sends each bar its line (when it changed) and the drawer a snapshot (when
/// it changed).
pub fn refresh(st: &mut State) {
    if st.bars.is_empty() && st.boards.is_empty() {
        st.last_board.clear();
        return;
    }
    let snap = st.yard.snapshot();
    if !st.bars.is_empty() {
        let mut bars = std::mem::take(&mut st.bars);
        bars.retain_mut(|(sub, lamp, last)| {
            let line = serde_json::to_string(&coupler_core::bar::line(
                &snap,
                *lamp,
                &st.yard.config().bar,
            ))
            .unwrap_or_default();
            if line == *last {
                return true;
            }
            *last = line;
            sub.send(last)
        });
        st.bars = bars;
    }
    if st.boards.is_empty() {
        st.last_board.clear();
    } else {
        let line = event_line(&Event::Snapshot {
            snapshot: Box::new(snap),
        });
        broadcast_board(st, &line);
    }
}

/// Starts `coupler-board`, preferring the one installed next to `coupler`,
/// at most every 5 seconds.
fn start_board(d: &Shared, st: &mut State) {
    if !d.board
        || st
            .board_started
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
    {
        return;
    }
    st.board_started = Some(Instant::now());
    let local = paths::exe()
        .as_ref()
        .and_then(|e| e.parent())
        .map(|dir| dir.join("coupler-board"))
        .filter(|p| p.exists());
    let bin = local
        .map(|p| p.into_os_string())
        .unwrap_or_else(|| "coupler-board".into());
    let mut cmd = std::process::Command::new(&bin);
    cmd.stdin(std::process::Stdio::null());
    for (var, value) in st.session.as_ref().map(Session::vars).into_iter().flatten() {
        match value {
            Some(v) => cmd.env(var, v),
            None => cmd.env_remove(var),
        };
    }
    // A development daemon's drawer leaves the installed ones alone.
    if let Some(dir) = std::env::var_os("COUPLER_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        cmd.env(
            "BAR_ANCHOR_RUNTIME_DIR",
            std::path::PathBuf::from(dir).join("bar-anchor"),
        );
    }
    if let Ok(f) = paths::open_log(&paths::board_log())
        && let Ok(f2) = f.try_clone()
    {
        cmd.stdout(f).stderr(f2);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("coupler: cannot start {}: {e}", bin.to_string_lossy()),
    }
}

/// Delivers a show or toggle to the drawer, starting it when none is
/// connected.
fn to_board(d: &Shared, st: &mut State, ev: Event, session: Option<Session>) {
    if session.is_some() {
        st.session = session;
    }
    if broadcast(&mut st.boards, &event_line(&ev)) > 0 {
        return;
    }
    let show = match ev {
        Event::Toggle { anchor, tab } | Event::Show { anchor, tab } => Event::Show { anchor, tab },
        other => other,
    };
    if matches!(show, Event::Hide) {
        return;
    }
    st.pending = Some(show);
    // A click is worth starting it now, however recent the last try.
    st.board_started = None;
    start_board(d, st);
}

/// Opens the drawer directly on a named tab (used by Telegraph unlock actions).
pub fn open_tab(d: &Shared, tab: &str) {
    let mut st = d.lock();
    let session = st.session.clone();
    to_board(
        d,
        &mut st,
        Event::Show {
            anchor: None,
            tab: Some(tab.to_string()),
        },
        session,
    );
}

fn subscribe(d: &Shared, kind: SubKind, lamp: Option<Lamp>, w: Stream) -> Option<u64> {
    let mut st = d.lock();
    st.next_sub += 1;
    let id = st.next_sub;
    let sub = Sub::new(id, w);
    match kind {
        SubKind::Board => {
            let line = event_line(&Event::Snapshot {
                snapshot: Box::new(st.yard.snapshot()),
            });
            let mut ok = sub.send(&line);
            if let Some(p) = st.pending.take() {
                ok &= sub.send(&event_line(&p));
            }
            if ok {
                st.last_board = line;
                st.boards.push(sub);
            } else {
                return None;
            }
        }
        SubKind::Bar => {
            let lamp = lamp.unwrap_or_default();
            let line = bar_line(&st, lamp);
            sub.send(&line).then(|| st.bars.push((sub, lamp, line)))?;
        }
        SubKind::Watch => {
            // Every device first, then one line per change.
            let mut ok = true;
            let seed = st.watches.is_empty();
            let mut seeded = Vec::new();
            for dev in st.yard.devices() {
                let public = dev.public();
                ok &= sub.send(&serde_json::to_string(&public).unwrap_or_default());
                if seed {
                    seeded.push((dev.id.clone(), public));
                }
            }
            if ok {
                if seed {
                    st.last_watches = seeded.into_iter().collect();
                }
                st.watches.push(sub);
            } else {
                return None;
            }
        }
        SubKind::WatchVolumes => {
            let mut ok = true;
            let seed = st.volume_watches.is_empty();
            let mut seeded = Vec::new();
            for vol in st.yard.volumes() {
                let public = vol.public();
                ok &= sub.send(&serde_json::to_string(&public).unwrap_or_default());
                if seed {
                    seeded.push((vol.id.clone(), public));
                }
            }
            if ok {
                if seed {
                    st.last_volume_watches = seeded.into_iter().collect();
                }
                st.volume_watches.push(sub);
            } else {
                return None;
            }
        }
        SubKind::WatchPhones => {
            let mut ok = true;
            let seed = st.phone_watches.is_empty();
            let mut seeded = Vec::new();
            for p in &st.yard.phones().phones {
                ok &= sub.send(&serde_json::to_string(p).unwrap_or_default());
                if seed {
                    seeded.push((p.id.clone(), p.clone()));
                }
            }
            if ok {
                if seed {
                    st.last_phone_watches = seeded.into_iter().collect();
                }
                st.phone_watches.push(sub);
            } else {
                return None;
            }
        }
    }
    Some(id)
}

fn unsubscribe(d: &Shared, id: u64) {
    let stop_scan = {
        let mut st = d.lock();
        st.bars.retain(|(s, _, _)| s.id != id);
        st.boards.retain(|s| s.id != id);
        let mut stop_scan = false;
        if st.boards.is_empty() {
            st.last_board.clear();
            st.board_visible = false;
            if st.yard.discovering() {
                stop_scan = true;
            }
        }
        st.watches.retain(|s| s.id != id);
        if st.watches.is_empty() {
            st.last_watches.clear();
        }
        st.volume_watches.retain(|s| s.id != id);
        if st.volume_watches.is_empty() {
            st.last_volume_watches.clear();
        }
        st.phone_watches.retain(|s| s.id != id);
        if st.phone_watches.is_empty() {
            st.last_phone_watches.clear();
        }
        stop_scan
    };
    if stop_scan {
        let d2 = d.clone();
        std::thread::spawn(move || {
            let _ = crate::pair::discover(&d2, false);
        });
    }
}

fn retire(st: &mut State) -> ! {
    broadcast(&mut st.boards, &event_line(&Event::Quit));
    std::thread::sleep(Duration::from_millis(200));
    std::process::exit(0);
}

/// Connects or disconnects a device by id, waiting for BlueZ.
fn connect(d: &Shared, id: &str, on: bool) -> Reply {
    let found = {
        let st = d.lock();
        st.yard.devices().iter().find(|x| x.id == id).cloned()
    };
    let Some(dev) = found else {
        return Reply::err(format!("no device {id}"));
    };
    let Some(addr) = dev.address.as_deref() else {
        return Reply::err(format!(
            "{} is not a Bluetooth device; it connects on its own",
            dev.name
        ));
    };
    let path = d.lock().yard.bt_path(addr).map(String::from);
    let Some(path) = path else {
        return Reply::err(format!("BlueZ no longer knows {}", dev.name));
    };
    match crate::system::connect(&path, on) {
        Ok(()) => Reply::ok(),
        Err(e) => Reply::err(format!(
            "cannot {} {}: {e:#}",
            if on { "connect" } else { "disconnect" },
            dev.name
        )),
    }
}

fn handle(d: Shared, stream: Stream) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut writer = stream;
    let mut lines = BufReader::new(read_half).lines();
    while let Some(Ok(mut line)) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        let parsed = serde_json::from_str::<Request>(&line);
        coupler_core::drives::zeroize_string(&mut line);
        let req: Request = match parsed {
            Ok(r) => r,
            Err(e) => {
                let _ = send_line(
                    &mut writer,
                    &serde_json::to_string(&Reply::err(format!("bad request: {e}")))
                        .unwrap_or_default(),
                );
                continue;
            }
        };
        let reply = match req {
            Request::Ping => Reply {
                version: Some(coupler_core::version()),
                stale: paths::exe_replaced(),
                ..Reply::ok()
            },
            Request::Quit => {
                let _ = send_line(
                    &mut writer,
                    &serde_json::to_string(&Reply::ok()).unwrap_or_default(),
                );
                retire(&mut d.lock());
            }
            Request::Snapshot => Reply {
                snapshot: Some(Box::new(d.lock().yard.snapshot())),
                ..Reply::ok()
            },
            Request::Subscribe { kind, lamp, .. } => {
                let _ = writer.set_write_timeout(Some(Duration::from_secs(2)));
                let Some(id) = subscribe(&d, kind, lamp, writer) else {
                    return;
                };
                // It sends nothing more; this is how its end is noticed.
                while let Some(Ok(_)) = lines.next() {}
                unsubscribe(&d, id);
                return;
            }
            Request::Toggle {
                anchor,
                session,
                tab,
            } => {
                let mut st = d.lock();
                to_board(&d, &mut st, Event::Toggle { anchor, tab }, session);
                Reply::ok()
            }
            Request::Show {
                anchor,
                session,
                tab,
            } => {
                let mut st = d.lock();
                to_board(&d, &mut st, Event::Show { anchor, tab }, session);
                Reply::ok()
            }
            Request::Hide => {
                let mut st = d.lock();
                st.pending = None;
                broadcast(&mut st.boards, &event_line(&Event::Hide));
                Reply::ok()
            }
            Request::Light { action } => {
                let (tx, rx) = mpsc::channel();
                let _ = d.lights.send(crate::lights::Cmd::Apply(action, tx));
                match rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(Ok(what)) => Reply {
                        message: Some(what),
                        ..Reply::ok()
                    },
                    Ok(Err(e)) => Reply::err(e),
                    Err(_) => Reply::err("the lights did not answer in time"),
                }
            }
            Request::Headset { action } => match set_headset(&d, action) {
                Ok(what) => Reply {
                    message: Some(what),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::SavePreset { preset } => match save_preset(&preset) {
                Ok(()) => {
                    // The lights are on it now.
                    d.lock().yard.set_applied(Some(preset.name.clone()));
                    Reply {
                        message: Some(format!("saved {}", preset.name)),
                        ..Reply::ok()
                    }
                }
                Err(e) => Reply::err(e),
            },
            Request::Discover { on } => match crate::pair::discover(&d, on) {
                Ok(()) => Reply::ok(),
                Err(e) => Reply::err(format!("cannot look for devices: {e:#}")),
            },
            Request::Pair {
                address,
                auto_trust,
            } => match crate::pair::pair(&d, &address, auto_trust) {
                Ok(()) => Reply {
                    message: Some("paired and connected".into()),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(format!("cannot pair: {e:#}")),
            },
            Request::CancelPair => match crate::pair::cancel_pair(&d) {
                Ok(()) => Reply::ok(),
                Err(e) => Reply::err(format!("{e:#}")),
            },
            Request::Confirm { accept } => match crate::pair::confirm(accept) {
                Ok(()) => Reply::ok(),
                Err(e) => Reply::err(format!("{e:#}")),
            },
            Request::SubmitPin { value } => match crate::pair::submit_pin(value) {
                Ok(()) => Reply::ok(),
                Err(e) => Reply::err(format!("{e:#}")),
            },
            Request::SetTrusted { id, trusted } => match crate::pair::set_trusted(&d, &id, trusted)
            {
                Ok(()) => Reply {
                    message: Some(if trusted {
                        "trusted".into()
                    } else {
                        "untrusted".into()
                    }),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(format!("cannot update trust: {e:#}")),
            },
            Request::Forget { id } => match crate::pair::forget(&d, &id) {
                Ok(()) => Reply {
                    message: Some("forgot device".into()),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(format!("cannot forget: {e:#}")),
            },
            Request::RePair { id, auto_trust } => match crate::pair::re_pair(&d, &id, auto_trust) {
                Ok(()) => Reply {
                    message: Some("re-paired and connected".into()),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(format!("cannot re-pair: {e:#}")),
            },
            Request::ResetAdapter => match crate::hci::start_unit(crate::hci::WATCHDOG_UNIT) {
                Ok(()) => {
                    crate::system::note_adapter_reset();
                    let d2 = d.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(4));
                        crate::system::refresh_diagnostics(&d2);
                    });
                    Reply {
                        message: Some("restarting UB500 dongle via bt-dongle-watchdog".into()),
                        ..Reply::ok()
                    }
                }
                Err(e) => Reply::err(format!("{e:#}")),
            },
            Request::ForceCentral => match crate::hci::start_unit(crate::hci::FORCE_CENTRAL_UNIT) {
                Ok(()) => {
                    let d2 = d.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(4));
                        crate::system::refresh_diagnostics(&d2);
                    });
                    Reply {
                        message: Some("switching classic links to CENTRAL".into()),
                        ..Reply::ok()
                    }
                }
                Err(e) => Reply::err(format!("{e:#}")),
            },
            Request::RefreshDiagnostics => {
                crate::system::refresh_diagnostics(&d);
                Reply::ok()
            }
            Request::BoardVisible { open } => {
                {
                    let mut st = d.lock();
                    st.board_visible = open;
                }
                if open {
                    crate::drives::refresh_usage(&d);
                    let _ = d.tuning.send(crate::tuning::Cmd::Look);
                    let _ = d.phones.send(crate::phones::Cmd::Refresh(None));
                    let _ = d.deck.send(crate::deck::Cmd::Refresh);
                }
                Reply::ok()
            }
            Request::DriveMount { id, read_only } => {
                match crate::drives::mount(&d, &id, read_only) {
                    Ok(mp) => Reply {
                        message: Some(mp),
                        ..Reply::ok()
                    },
                    Err(e) => Reply::err(e),
                }
            }
            Request::DriveEject { id, lazy, quick } => {
                match crate::drives::eject(&d, id.as_deref(), lazy, quick) {
                    Ok((volume_id, msg)) => Reply {
                        message: Some(msg),
                        volume_id: Some(volume_id),
                        ..Reply::ok()
                    },
                    Err(e) => Reply::err(e),
                }
            }
            Request::DriveUnlock {
                id,
                passphrase,
                use_broker,
            } => match crate::drives::unlock(&d, &id, passphrase, use_broker) {
                Ok(msg) => Reply {
                    message: Some(msg),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::DriveLock { id } => match crate::drives::lock(&d, &id) {
                Ok(msg) => Reply {
                    message: Some(msg),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::DriveIgnoreHeld { id } => match crate::drives::ignore_held(&d, &id) {
                Ok(()) => Reply::ok(),
                Err(e) => Reply::err(e),
            },
            Request::DriveHandles { id } => match crate::drives::query_handles(&d, &id) {
                Ok(handles) => Reply {
                    handles,
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::DriveRefreshHandles { id } => match crate::drives::refresh_handles(&d, &id) {
                Ok(handles) => Reply {
                    message: Some(format!("{} open handle(s)", handles.len())),
                    handles,
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::DriveCloseBlocker { id, pid, force } => {
                match crate::drives::close_blocker(&d, &id, pid, force) {
                    Ok(msg) => Reply {
                        message: Some(msg),
                        ..Reply::ok()
                    },
                    Err(e) => Reply::err(e),
                }
            }
            Request::DrivePromptUnlock { id } => match crate::drives::prompt_unlock(&d, &id) {
                Ok(()) => Reply::ok(),
                Err(e) => Reply::err(e),
            },
            Request::DriveCancelUnlock => {
                crate::drives::cancel_unlock(&d);
                Reply::ok()
            }
            Request::Open { view, session } => {
                let _ = d.camera.send(crate::camera::Cmd::Refresh);
                let mut st = d.lock();
                to_board(&d, &mut st, Event::Open { view }, session);
                Reply::ok()
            }
            Request::Mat { action } => match d.mat_apply(action, Duration::from_secs(5)) {
                Ok(msg) => Reply {
                    message: Some(msg),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::Camera { action } => match d.camera_apply(action, Duration::from_secs(6)) {
                Ok(msg) => Reply {
                    message: Some(msg),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::Scene { name } => match crate::scenes::run_scene(&d, &name) {
                Ok((summary, _)) => Reply {
                    message: Some(summary),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::SaveScene { scene } => match save_scene_file(&scene) {
                Ok(()) => Reply {
                    message: Some(format!("saved scene {}", scene.name)),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::DeleteScene { name } => match delete_scene_file(&name) {
                Ok(()) => Reply {
                    message: Some(format!("deleted scene {name}")),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::SaveCameraPreset { preset } => match save_camera_preset_file(&preset) {
                Ok(()) => Reply {
                    message: Some(format!("saved camera preset {}", preset.name)),
                    ..Reply::ok()
                },
                Err(e) => Reply::err(e),
            },
            Request::PhoneRefresh => {
                let (tx, rx) = mpsc::channel();
                let _ = d.phones.send(crate::phones::Cmd::Refresh(Some(tx)));
                match rx.recv_timeout(Duration::from_secs(15)) {
                    Ok(Ok(())) => Reply {
                        snapshot: Some(Box::new(d.lock().yard.snapshot())),
                        ..Reply::ok()
                    },
                    Ok(Err(e)) => Reply::err(e),
                    Err(_) => Reply::err("phone refresh timed out"),
                }
            }
            Request::PhoneMirror { target, session } => {
                match crate::phones::mirror(&d, target.as_deref(), session) {
                    Ok(msg) => Reply {
                        message: Some(msg),
                        ..Reply::ok()
                    },
                    Err(e) => Reply::err(e),
                }
            }
            Request::PhoneRestartAdb => {
                let (tx, rx) = mpsc::channel();
                let _ = d.phones.send(crate::phones::Cmd::RestartAdb(tx));
                match rx.recv_timeout(Duration::from_secs(15)) {
                    Ok(Ok(msg)) => Reply {
                        message: Some(msg),
                        ..Reply::ok()
                    },
                    Ok(Err(e)) => Reply::err(e),
                    Err(_) => Reply::err("adb restart timed out"),
                }
            }
            Request::PhoneClaim {
                target,
                holder,
                pid,
                ttl_secs,
            } => {
                let pid_start = pid.and_then(crate::phones::pid_start_ticks);
                let mut st = d.lock();
                match st.yard.claim_phone(
                    &target,
                    &holder,
                    pid,
                    pid_start,
                    ttl_secs,
                    now_ms(),
                    crate::phones::pid_is_alive,
                ) {
                    Ok((phone, created)) => {
                        st.phones = st.yard.phones().clone();
                        emit_phone_watches(&mut st);
                        refresh(&mut st);
                        Reply {
                            message: Some(format!(
                                "{} {}",
                                if created { "claimed" } else { "using" },
                                phone.name
                            )),
                            phone: Some(phone),
                            lease_created: created,
                            ..Reply::ok()
                        }
                    }
                    Err(e) => Reply::err(e),
                }
            }
            Request::PhoneRelease {
                target,
                holder,
                token,
                force,
            } => {
                let mut st = d.lock();
                match st
                    .yard
                    .release_phone(&target, holder.as_deref(), token, force)
                {
                    Ok(phone) => {
                        st.phones = st.yard.phones().clone();
                        emit_phone_watches(&mut st);
                        refresh(&mut st);
                        Reply {
                            message: Some(format!("released {}", phone.name)),
                            phone: Some(phone),
                            ..Reply::ok()
                        }
                    }
                    Err(e) => Reply::err(e),
                }
            }
            Request::Connect { id } => connect(&d, &id, true),
            Request::Disconnect { id } => connect(&d, &id, false),
        };
        if !send_line(
            &mut writer,
            &serde_json::to_string(&reply).unwrap_or_default(),
        ) {
            return;
        }
    }
}

/// Sets the headset's sidetone or EQ preset, waiting for the `tuning`
/// thread.
pub(crate) fn set_headset(d: &Shared, action: HeadsetAction) -> Result<String, String> {
    let asked = match action {
        HeadsetAction::Sidetone(v) => Tuning {
            sidetone: Some(v),
            ..Default::default()
        },
        HeadsetAction::Eq(slot) => Tuning {
            eq: Some(slot),
            ..Default::default()
        },
    };
    if asked.valid() != asked {
        return Err(format!(
            "sidetone is 0 to {}, an EQ preset 0 to {}",
            headset::SIDETONE_MAX,
            headset::EQ_PRESETS.len() - 1
        ));
    }
    let (tx, rx) = mpsc::channel();
    let _ = d.tuning.send(crate::tuning::Cmd::Set(action, tx));
    rx.recv_timeout(HEADSET_WAIT)
        .unwrap_or_else(|_| Err("the headset did not answer in time".into()))
}

/// Writes a preset into config.toml, keeping its comments. A stowed
/// symlink stays a symlink: the file it points at is rewritten (through a
/// temporary file beside it). The config watch applies it.
fn save_preset(p: &coupler_core::config::Preset) -> Result<(), String> {
    let link = paths::config_file();
    let file = std::fs::canonicalize(&link).unwrap_or(link);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read {}: {e}", file.display())),
    };
    let out = coupler_core::config_edit::save_preset(&text, p)?;
    if let Some(dir) = file.parent() {
        let _ = paths::private_dir(dir);
    }
    let tmp = file.with_extension("toml.coupler-tmp");
    std::fs::write(&tmp, out)
        .and_then(|_| std::fs::rename(&tmp, &file))
        .map_err(|e| format!("cannot write {}: {e}", file.display()))
}

fn rig_or_config_target() -> (std::path::PathBuf, Option<Config>) {
    let rig = paths::rig_file();
    if rig.exists() {
        let base_text = std::fs::read_to_string(paths::config_file()).unwrap_or_default();
        let base = Config::parse(&base_text).unwrap_or_default();
        (std::fs::canonicalize(&rig).unwrap_or(rig), Some(base))
    } else {
        let link = paths::config_file();
        (std::fs::canonicalize(&link).unwrap_or(link), None)
    }
}

fn rewrite_toml_file(file: &std::path::Path, out: String) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        let _ = paths::private_dir(dir);
    }
    let tmp = file.with_extension("toml.coupler-tmp");
    std::fs::write(&tmp, out)
        .and_then(|_| std::fs::rename(&tmp, file))
        .map_err(|e| format!("cannot write {}: {e}", file.display()))
}

fn save_scene_file(scene: &coupler_core::config::Scene) -> Result<(), String> {
    let (file, base) = rig_or_config_target();
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read {}: {e}", file.display())),
    };
    let out = coupler_core::config_edit::save_scene(&text, scene, base.as_ref())?;
    rewrite_toml_file(&file, out)
}

fn delete_scene_file(name: &str) -> Result<(), String> {
    let (file, _) = rig_or_config_target();
    let text = std::fs::read_to_string(&file)
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let out = coupler_core::config_edit::delete_scene(&text, name)?;
    rewrite_toml_file(&file, out)
}

fn save_camera_preset_file(preset: &coupler_core::config::CameraPreset) -> Result<(), String> {
    let (file, base) = rig_or_config_target();
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read {}: {e}", file.display())),
    };
    let out = coupler_core::config_edit::save_camera_preset(&text, preset, base.as_ref())?;
    rewrite_toml_file(&file, out)
}

/// How often the history is pruned while the daemon runs.
const PRUNE_EVERY: Duration = Duration::from_secs(24 * 3600);

/// Writes the history, and refits a device's drain when its battery
/// changed, handing the fit to the yard.
fn store_thread(d: Shared, store: Store, rx: mpsc::Receiver<StoreOp>) {
    let refit = |ids: &[String], now: u64| {
        let fits: Vec<_> = ids
            .iter()
            .filter_map(|id| match store.drain(id, now) {
                Ok(f) => Some((id.clone(), f)),
                Err(e) => {
                    eprintln!("coupler: history: {e:#}");
                    None
                }
            })
            .collect();
        if !fits.is_empty() {
            update(&d, |y| {
                for (id, f) in fits {
                    y.set_drain(&id, f);
                }
            });
        }
    };
    if let Ok(ids) = store.device_ids() {
        refit(&ids, now_ms());
    }
    let mut notifier = crate::alerts::Notifier::new();
    check_wear(&d, &store, now_ms());
    let mut next_prune = Instant::now() + PRUNE_EVERY;
    let prune = || {
        let now = now_ms();
        let keep = d.lock().yard.config().history.keep_days as u64 * 86_400_000;
        check_wear(&d, &store, now);
        store.prune(now.saturating_sub(keep)).map(|_| ())
    };
    loop {
        let wait = next_prune.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(StoreOp::Tuning(t)) => {
                if let Err(e) = store.set_tuning(&headset::device_id(), t) {
                    eprintln!("coupler: history: {e:#}");
                }
            }
            Ok(StoreOp::Changes(changes, now)) => {
                let r = store.record(&changes, now);
                let ids: Vec<String> = changes
                    .iter()
                    .filter(|c| c.battery || c.connection)
                    .filter(|c| c.device.battery_percent.is_some())
                    .map(|c| c.device.id.clone())
                    .collect();
                refit(&ids, now);
                let ids: Vec<&str> = changes.iter().map(|c| c.device.id.as_str()).collect();
                alert(&d, &store, &mut notifier, &ids, now);
                if let Err(e) = r {
                    eprintln!("coupler: history: {e:#}");
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Err(e) = prune() {
                    eprintln!("coupler: history: {e:#}");
                }
                next_prune = Instant::now() + PRUNE_EVERY;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if Instant::now() >= next_prune {
            if let Err(e) = prune() {
                eprintln!("coupler: history: {e:#}");
            }
            next_prune = Instant::now() + PRUNE_EVERY;
        }
    }
}

/// Wear, at start and once a day: shown on the device, and reported once
/// through `[battery] wear_command` (Nate's files a Waybill task).
fn check_wear(d: &Shared, store: &Store, now: u64) {
    let Ok(ids) = store.device_ids() else {
        return;
    };
    let (cmd, names) = {
        let mut names = store.device_names().unwrap_or_default();
        let st = d.lock();
        for x in st.yard.devices() {
            names.insert(x.id.clone(), x.name.clone());
        }
        (st.yard.config().battery.wear_command.clone(), names)
    };
    let mut found = vec![];
    for id in ids {
        let w = match store.wear(&id, now) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("coupler: history: {e:#}");
                continue;
            }
        };
        let percent = w.map(|w| ((w.drain_now / w.drain_then - 1.0) * 100.0).round() as u16);
        found.push((id.clone(), percent));
        let Some(w) = w else { continue };
        if cmd.is_empty() || store.wear_reported(&id).unwrap_or(true) {
            continue;
        }
        let name = names.get(&id).cloned().unwrap_or_else(|| id.clone());
        let note = format!(
            "Coupler sees {name}'s battery wearing ({id}). Over the last 180 days it went from \
             {:.1}% to {:.1}% a day of drain, and from {:.1} to {:.1} hours for a full charge \
             (first 60 days against the last 60). History: {}.",
            w.drain_then,
            w.drain_now,
            w.charge_then,
            w.charge_now,
            paths::tilde(&paths::db_file())
        );
        let fill = |a: &String| {
            a.replace("{name}", &name)
                .replace("{id}", &id)
                .replace("{note}", &note)
        };
        let argv: Vec<String> = cmd.iter().map(fill).collect();
        // The history waits on this thread, so the command gets a limit.
        match crate::calls::output(&argv, Duration::from_secs(30)) {
            Ok(_) => {
                eprintln!("coupler: reported {name}'s battery wear");
                let _ = store.set_wear_reported(&id, now);
            }
            Err(e) => eprintln!("coupler: wear_command: {e}"),
        }
    }
    update(d, |y| {
        for (id, p) in &found {
            y.set_wear(id, *p);
        }
    });
}

/// One low-battery notification per device per discharge: the store keeps
/// which devices alerted, so a restart or a reconnect stays quiet, and
/// forgets one once it charges.
fn alert(
    d: &Shared,
    store: &Store,
    notifier: &mut crate::alerts::Notifier,
    ids: &[&str],
    now: u64,
) {
    use coupler_core::alert::{Step, message, step, urgency};
    let (devices, t, on) = {
        let st = d.lock();
        let cfg = st.yard.config();
        let devices: Vec<_> = st
            .yard
            .devices()
            .iter()
            .filter(|x| ids.contains(&x.id.as_str()))
            .cloned()
            .collect();
        (devices, cfg.thresholds(), cfg.battery.notify)
    };
    for dev in devices {
        let alerted = match store.alerted(&dev.id) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("coupler: history: {e:#}");
                continue;
            }
        };
        let r = match step(&dev, &t, alerted) {
            Step::Nothing => Ok(()),
            Step::Rearm => store.set_alerted(&dev.id, None),
            Step::Alert { percent } => {
                if on {
                    let (summary, body) = message(&dev, &t);
                    if let Err(e) = notifier.send(&summary, &body, urgency(&dev, &t)) {
                        eprintln!("coupler: cannot notify: {e:#}");
                    }
                }
                // Kept even when notifications are off, so turning them on
                // does not alert for a discharge already under way.
                store.set_alerted(&dev.id, Some((now, percent)))
            }
        };
        if let Err(e) = r {
            eprintln!("coupler: history: {e:#}");
        }
    }
}

/// Rereads the config when its file changes, following a stowed symlink to
/// the directory that really holds it.
fn watch_config(d: Shared) {
    let Ok(ino) = crate::notify::Inotify::new() else {
        return;
    };
    let file = paths::config_file();
    let rig = paths::rig_file();
    let _ = paths::private_dir(&paths::config_dir());
    let mut dirs = vec![paths::config_dir()];
    for p in [&file, &rig] {
        if let Ok(real) = std::fs::canonicalize(p)
            && let Some(parent) = real.parent()
            && !dirs.iter().any(|x| x == parent)
        {
            dirs.push(parent.to_path_buf());
        }
    }
    for dir in &dirs {
        let _ = ino.add(dir, crate::notify::CHANGES);
    }
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rig_name = rig
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let read_pair = || {
        (
            std::fs::read_to_string(&file).ok(),
            std::fs::read_to_string(&rig).ok(),
        )
    };
    let mut last = read_pair();
    loop {
        let Ok(events) = ino.wait(None) else {
            return;
        };
        if !events
            .iter()
            .any(|e| e.name == name || e.name == rig_name || e.name.is_empty())
        {
            continue;
        }
        // Editors write in steps; read once they are done.
        std::thread::sleep(Duration::from_millis(200));
        let now = read_pair();
        if now == last {
            continue;
        }
        last = now;
        match Config::load() {
            (cfg, None) => {
                eprintln!("coupler: config reloaded");
                let _ = d
                    .lights
                    .send(crate::lights::Cmd::Config(Box::new(cfg.clone())));
                let _ = d
                    .mat
                    .send(crate::mm700::Cmd::Config(Box::new(cfg.mat.clone())));
                let _ = d
                    .camera
                    .send(crate::camera::Cmd::Config(Box::new(cfg.clone())));
                let _ = d
                    .phones
                    .send(crate::phones::Cmd::Config(Box::new(cfg.clone())));
                let _ = d.deck.send(crate::deck::Cmd::Config(Box::new(cfg.clone())));
                update(&d, |y| y.set_config(cfg));
                crate::drives::reload_config(&d);
                d.follow.notify();
                // A changed preset or threshold changes the lamp without
                // changing a device.
                refresh(&mut d.lock());
            }
            (_, Some(e)) => eprintln!("coupler: {e}; keeping the config in use"),
        }
    }
}

/// The history, or one in memory when the file cannot be used (a full disk,
/// a damaged database): the lamp and the alerts matter more than the log.
fn open_store(keep_ms: u64) -> Result<Store> {
    let file = paths::db_file();
    let opened = Store::open(&file).and_then(|s| {
        s.prune(now_ms().saturating_sub(keep_ms))?;
        Ok(s)
    });
    opened.or_else(|e| {
        eprintln!(
            "coupler: history: {e:#}; running without {} until the daemon restarts",
            paths::tilde(&file)
        );
        Store::in_memory()
    })
}

/// Ends the daemon when its socket is gone or another took its place:
/// nobody can reach it any more, so it would only go on watching drives and
/// lights unseen. Test runs that delete their runtime folder used to leave
/// such daemons behind for days. systemd starts the real one again.
fn guard_socket(d: Shared) {
    use std::os::unix::fs::MetadataExt;
    let path = paths::socket_path();
    let id = || std::fs::metadata(&path).ok().map(|m| (m.dev(), m.ino()));
    let bound = id();
    let Ok(ino) = crate::notify::Inotify::new() else {
        return;
    };
    let mask = crate::notify::CHANGES | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;
    if ino.add(&paths::runtime_dir(), mask).is_err() {
        return;
    }
    loop {
        if id() != bound {
            eprintln!("coupler: {} is gone; quitting", path.display());
            broadcast(&mut d.lock().boards, &event_line(&Event::Quit));
            std::thread::sleep(Duration::from_millis(200));
            std::process::exit(1);
        }
        if ino.wait(None).is_err() {
            return;
        }
    }
}

/// `coupler daemon`.
pub fn run() -> Result<i32> {
    let (cfg, cfg_error) = Config::load();
    if let Some(e) = cfg_error {
        eprintln!("coupler: {e}; using the defaults");
    }
    let Some(lock) = Listener::lock()? else {
        eprintln!(
            "coupler: {}",
            coupler_core::transport::AlreadyRunning(paths::socket_path())
        );
        return Ok(coupler_core::transport::ALREADY_RUNNING);
    };
    let store = open_store(cfg.history.keep_days as u64 * 86_400_000)?;
    let (store_tx, store_rx) = mpsc::channel::<StoreOp>();
    let (lights_tx, lights_rx) = mpsc::channel();
    let (tuning_tx, tuning_rx) = mpsc::channel();
    let (mat_tx, mat_rx) = mpsc::channel();
    let (camera_tx, camera_rx) = mpsc::channel();
    let (phones_tx, phones_rx) = mpsc::channel();
    let (deck_tx, deck_rx) = mpsc::channel();
    let board = std::env::var_os("COUPLER_NO_BOARD").is_none_or(|v| v.is_empty() || v == "0");
    let mut yard = Yard::new(cfg);
    match store.tuning(&headset::device_id()) {
        Ok(t) => yard.set_tuning(t),
        Err(e) => eprintln!("coupler: history: {e:#}"),
    }
    yard.refresh(now_ms());
    let d: Shared = Arc::new(Daemon {
        state: Mutex::new(State {
            yard,
            bars: vec![],
            boards: vec![],
            last_board: String::new(),
            watches: vec![],
            last_watches: HashMap::new(),
            volume_watches: vec![],
            last_volume_watches: HashMap::new(),
            phone_watches: vec![],
            last_phone_watches: HashMap::new(),
            pending: None,
            board_started: None,
            session: Session::current(),
            next_sub: 0,
            pairing: Default::default(),
            adapter: None,
            volumes: vec![],
            session_locked: false,
            unlock_prompt: None,
            mat: Default::default(),
            camera: Default::default(),
            active_scene: None,
            scene_results: vec![],
            active_triggers: vec![],
            phones: Default::default(),
            soon: false,
            board_visible: false,
        }),
        store: store_tx,
        lights: lights_tx,
        tuning: tuning_tx,
        mat: mat_tx,
        camera: camera_tx,
        phones: phones_tx,
        deck: deck_tx,
        follow: FollowSignal::new(),
        board,
    });
    {
        let d = d.clone();
        std::thread::spawn(move || store_thread(d, store, store_rx));
    }
    let listener = Listener::bind_locked(lock)?;
    eprintln!(
        "coupler: {} (history {})",
        coupler_core::version(),
        paths::tilde(&paths::db_file())
    );
    {
        let d = d.clone();
        std::thread::spawn(move || guard_socket(d));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || crate::lights::run(d, lights_rx));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || crate::tuning::run(d, tuning_rx));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || crate::mm700::run(d, mat_rx));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || crate::camera::run(d, camera_rx));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || crate::phones::run(d, phones_rx));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || crate::deck::run(d, deck_rx));
    }
    if std::env::var_os("COUPLER_NO_SYSTEM").is_none_or(|v| v.is_empty() || v == "0") {
        let d1 = d.clone();
        std::thread::spawn(move || crate::system::run(d1));
        let d2 = d.clone();
        std::thread::spawn(move || crate::hid::run(d2));
        let d3 = d.clone();
        std::thread::spawn(move || crate::drives::run(d3));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || watch_config(d));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || crate::follow::run(d));
    }
    if std::env::var_os("COUPLER_NO_CALENDAR").is_none_or(|v| v.is_empty() || v == "0") {
        let d = d.clone();
        std::thread::spawn(move || crate::calls::run(d));
    }
    loop {
        match listener.accept() {
            Ok(stream) => {
                let d = d.clone();
                std::thread::spawn(move || handle(d, stream));
            }
            Err(e) => {
                eprintln!("coupler: accept: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

#[cfg(test)]
pub(crate) use tests::test_shared;

#[cfg(test)]
mod tests {
    use super::*;
    use coupler_core::model::{Device, Kind, LightState, Via};
    use std::io::Read;

    #[cfg(test)]
    pub(crate) fn test_shared() -> Shared {
        let (store_tx, _store_rx) = mpsc::channel();
        let (lights_tx, _lights_rx) = mpsc::channel();
        let (tuning_tx, _tuning_rx) = mpsc::channel();
        let (mat_tx, _mat_rx) = mpsc::channel();
        let (camera_tx, _camera_rx) = mpsc::channel();
        let (phones_tx, _phones_rx) = mpsc::channel();
        let (deck_tx, _deck_rx) = mpsc::channel();
        Arc::new(Daemon {
            state: Mutex::new(tests::test_state()),
            store: store_tx,
            lights: lights_tx,
            tuning: tuning_tx,
            mat: mat_tx,
            camera: camera_tx,
            phones: phones_tx,
            deck: deck_tx,
            follow: FollowSignal::new(),
            board: false,
        })
    }

    fn test_state() -> State {
        State {
            yard: Yard::new(Config::default()),
            bars: vec![],
            boards: vec![],
            last_board: String::new(),
            watches: vec![],
            last_watches: HashMap::new(),
            volume_watches: vec![],
            last_volume_watches: HashMap::new(),
            phone_watches: vec![],
            last_phone_watches: HashMap::new(),
            pending: None,
            board_started: None,
            session: None,
            next_sub: 0,
            pairing: Default::default(),
            adapter: None,
            volumes: vec![],
            session_locked: false,
            unlock_prompt: None,
            mat: Default::default(),
            camera: Default::default(),
            active_scene: None,
            scene_results: vec![],
            active_triggers: vec![],
            phones: Default::default(),
            soon: false,
            board_visible: false,
        }
    }

    fn sub_pair(id: u64) -> (Sub, Stream) {
        let (a, b) = Stream::pair().unwrap();
        b.set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        (Sub::new(id, a), b)
    }

    fn drain_lines(s: &mut Stream) -> Vec<String> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match s.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                // A read with a timeout is not restarted after a signal.
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => panic!("unexpected read error: {e}"),
            }
        }
        String::from_utf8(buf)
            .unwrap()
            .lines()
            .map(String::from)
            .collect()
    }

    #[test]
    fn board_broadcast_deduplicates_and_clears_when_empty() {
        let mut st = test_state();
        assert!(!broadcast_board(&mut st, r#"{"event":"snapshot","a":1}"#));
        assert!(st.last_board.is_empty());

        let (sub, mut rx) = sub_pair(1);
        st.boards.push(sub);
        assert!(broadcast_board(&mut st, r#"{"event":"snapshot","a":1}"#));
        assert!(!broadcast_board(&mut st, r#"{"event":"snapshot","a":1}"#));
        assert!(broadcast_board(&mut st, r#"{"event":"snapshot","a":2}"#));
        assert_eq!(
            drain_lines(&mut rx),
            vec![
                r#"{"event":"snapshot","a":1}"#,
                r#"{"event":"snapshot","a":2}"#,
            ]
        );
        st.boards.clear();
        assert!(!broadcast_board(&mut st, r#"{"event":"snapshot","a":2}"#));
        assert!(st.last_board.is_empty());
    }

    #[test]
    fn watch_emits_only_when_public_changes() {
        let mut st = test_state();
        let (sub, mut rx) = sub_pair(1);
        st.watches.push(sub);

        let mut dev = Device {
            id: "bt:aa".into(),
            kind: Kind::Mouse,
            name: "Mouse".into(),
            connected: true,
            battery_percent: Some(80),
            charging: Some(false),
            via: Via::Bluetooth,
            hours_left: Some(12.31),
            ..Default::default()
        };
        let mk = |d: &Device| {
            vec![Change {
                device: d.clone(),
                connection: false,
                battery: false,
                first: false,
                removed: !d.connected,
            }]
        };

        emit_watches(&mut st, &mk(&dev));
        // Non-public fields and rounding jitter must not emit.
        dev.bt_connected = Some(false);
        dev.wear_percent = Some(15);
        dev.light = Some(LightState {
            on: true,
            brightness: 50,
            mireds: 300,
        });
        dev.hours_left = Some(12.34);
        emit_watches(&mut st, &mk(&dev));

        // A real public change emits.
        dev.battery_percent = Some(79);
        emit_watches(&mut st, &mk(&dev));

        // Forgetting a device emits disconnected and clears its cache entry.
        dev.connected = false;
        dev.battery_percent = None;
        dev.charging = None;
        emit_watches(&mut st, &mk(&dev));
        assert!(!st.last_watches.contains_key("bt:aa"));

        let lines = drain_lines(&mut rx);
        assert_eq!(lines.len(), 3, "{lines:?}");
        let pcts: Vec<_> = lines
            .iter()
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).unwrap();
                (v["connected"].as_bool(), v["battery_percent"].as_u64())
            })
            .collect();
        assert_eq!(
            pcts,
            vec![
                (Some(true), Some(80)),
                (Some(true), Some(79)),
                (Some(false), None)
            ]
        );
    }
}
