//! Pairing from the drawer: discovery while the Pair tab is open, and
//! Pair, optional Trust, and Connect in one step with Coupler's own BlueZ
//! agent (`org.bluez.Agent1`), registered only while a pairing runs so it
//! never stands in for another program's agent.
//!
//! `RegisterAgent` and `Device1.Pair` share a single system-bus connection so
//! BlueZ routes interactive callbacks to Coupler even without
//! `RequestDefaultAgent`. Discovery has its own connection (BlueZ ties
//! discovery lifetime to the connection that started it) and stops cleanly
//! before pairing starts or when the drawer closes/disconnects.

use crate::daemon::{Shared, refresh, update};
use crate::dbus;
use anyhow::{Result, anyhow};
use coupler_core::model::{Confirm, PairError, PairStage, PinPrompt};
use coupler_core::now_ms;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use zbus::{Connection, ObjectPath, OwnedObjectPath, Variant};

const AGENT_PATH: &str = "/io/github/nathanielinman/coupler/agent";
/// Discovery stops on its own after this, even if the drawer never says.
const DISCOVER_FOR: Duration = Duration::from_secs(120);
/// How long a passkey confirmation waits for an answer.
const CONFIRM_WAIT: Duration = Duration::from_secs(30);
/// How long a PIN / passkey input waits for an answer.
const PIN_WAIT: Duration = Duration::from_secs(60);
/// How long `RePair` waits for a forgotten device to reappear during scan.
const REDISCOVER_WAIT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptAnswer {
    Confirm(bool),
    Pin(String),
    Canceled,
}

struct AnswerState {
    result: Option<Option<PromptAnswer>>,
    waker: Option<std::task::Waker>,
    done: bool,
}

struct AnswerChannel {
    state: Mutex<AnswerState>,
    cv: Condvar,
}

impl AnswerChannel {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(AnswerState {
                result: None,
                waker: None,
                done: false,
            }),
            cv: Condvar::new(),
        })
    }

    fn resolve(&self, result: Option<PromptAnswer>) -> bool {
        let waker = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.done || st.result.is_some() {
                return false;
            }
            st.result = Some(result);
            let w = st.waker.take();
            self.cv.notify_all();
            w
        };
        if let Some(w) = waker {
            w.wake();
        }
        true
    }

    fn finish(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.done = true;
        st.waker = None;
        self.cv.notify_all();
    }
}

struct WaitAnswer(Arc<AnswerChannel>);

impl Drop for WaitAnswer {
    fn drop(&mut self) {
        self.0.finish();
    }
}

impl std::future::Future for WaitAnswer {
    type Output = Option<PromptAnswer>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<PromptAnswer>> {
        let mut st = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = st.result.take() {
            st.done = true;
            return std::task::Poll::Ready(r);
        }
        st.waker = Some(cx.waker().clone());
        std::task::Poll::Pending
    }
}

struct AnswerGuard {
    d: Shared,
    ch: Arc<AnswerChannel>,
}

impl Drop for AnswerGuard {
    fn drop(&mut self) {
        self.ch.finish();
        let removed = {
            let mut active = answer_slot().lock().unwrap_or_else(|e| e.into_inner());
            if active.as_ref().is_some_and(|a| Arc::ptr_eq(a, &self.ch)) {
                *active = None;
                true
            } else {
                false
            }
        };
        if removed {
            let mut st = self.d.lock();
            st.yard.set_confirm(None);
            st.yard.set_pin(None);
            refresh(&mut st);
        }
    }
}

struct ActivePair {
    path: String,
    conn: Connection,
}

/// The discovery that runs (generation counter and stop sender).
static DISCOVERY: Mutex<(u64, Option<mpsc::Sender<()>>)> = Mutex::new((0, None));
/// Where the drawer's answer to a passkey or PIN prompt goes.
static ANSWER: OnceLock<Mutex<Option<Arc<AnswerChannel>>>> = OnceLock::new();
/// Currently active pairing attempt (target object path + connection).
static ACTIVE_PAIR: OnceLock<Mutex<Option<ActivePair>>> = OnceLock::new();
/// Serializes `pair()` and `re_pair()` (including rediscovery).
static PAIR_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
/// Per-flight cancel flag checked across `re_pair()` and `pair_inner()`.
static PAIR_CANCELED: AtomicBool = AtomicBool::new(false);

struct PairFlightGuard;

impl PairFlightGuard {
    fn acquire() -> Option<Self> {
        if PAIR_IN_FLIGHT.swap(true, Ordering::SeqCst) {
            return None;
        }
        PAIR_CANCELED.store(false, Ordering::SeqCst);
        Some(Self)
    }
}

impl Drop for PairFlightGuard {
    fn drop(&mut self) {
        PAIR_CANCELED.store(false, Ordering::SeqCst);
        PAIR_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}

fn is_pair_canceled() -> bool {
    PAIR_CANCELED.load(Ordering::SeqCst)
}

/// Clears active pairing slot and UI pairing state on every exit path.
struct PairBusyGuard {
    d: Shared,
}

impl Drop for PairBusyGuard {
    fn drop(&mut self) {
        *active_pair_slot().lock().unwrap_or_else(|e| e.into_inner()) = None;
        update(&self.d, |y| {
            y.set_pair_busy(None);
            y.set_display(None);
            y.set_confirm(None);
            y.set_pin(None);
        });
        refresh(&mut self.d.lock());
    }
}

fn answer_slot() -> &'static Mutex<Option<Arc<AnswerChannel>>> {
    ANSWER.get_or_init(|| Mutex::new(None))
}

fn active_pair_slot() -> &'static Mutex<Option<ActivePair>> {
    ACTIVE_PAIR.get_or_init(|| Mutex::new(None))
}

/// The first adapter's object path.
fn adapter(conn: &Connection) -> Result<String> {
    dbus::managed_objects(conn)?
        .into_iter()
        .filter(|(_, ifaces)| ifaces.contains_key(dbus::ADAPTER1))
        .map(|(p, _)| p)
        .min()
        .ok_or_else(|| anyhow!("no Bluetooth adapter"))
}

fn cached_or_discover_adapter(d: &Shared, conn: &Connection) -> Result<String> {
    if let Some(p) = d.lock().yard.adapter().map(String::from) {
        return Ok(p);
    }
    let p = adapter(conn)?;
    d.lock().yard.set_adapter(Some(p.clone()));
    Ok(p)
}

/// The adapter a device belongs to, from its object path
/// (`/org/bluez/hci1/dev_...`): the only one that can remove it.
fn adapter_of(device_path: &str) -> Result<&str> {
    device_path
        .rsplit_once("/dev_")
        .map(|(adapter, _)| adapter)
        .ok_or_else(|| anyhow!("{device_path} is not a BlueZ device"))
}

fn call<B>(conn: &Connection, path: &str, iface: &str, method: &str, body: &B) -> Result<()>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
{
    zbus::block_on(conn.call_method(Some(dbus::BLUEZ), path, Some(iface), method, body))?;
    Ok(())
}

async fn call_async<B>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<()>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
{
    conn.call_method(Some(dbus::BLUEZ), path, Some(iface), method, body)
        .await?;
    Ok(())
}

fn clear_discovery_if_current(d: &Shared, seq: u64) {
    let cleared = {
        let mut slot = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
        if slot.0 != seq {
            false
        } else {
            slot.1 = None;
            let mut st = d.lock();
            if st.yard.discovering() {
                st.yard.set_discovering(false);
                true
            } else {
                false
            }
        }
    };
    if cleared {
        refresh(&mut d.lock());
    }
}

fn discover_with<T: Send + 'static>(
    d: &Shared,
    on: bool,
    clear_error: bool,
    start: impl FnOnce() -> Result<T>,
    stop: impl FnOnce(T) + Send + 'static,
) -> Result<()> {
    let (seq, cleared_off) = {
        let mut slot = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
        slot.0 += 1;
        let was_running = slot
            .1
            .take()
            .map(|stop| {
                let _ = stop.send(());
            })
            .is_some();
        let mut cleared_off = false;
        if !on {
            let mut st = d.lock();
            if was_running || st.yard.discovering() {
                st.yard.set_discovering(false);
                cleared_off = true;
            }
        }
        (slot.0, cleared_off)
    };
    if !on {
        if cleared_off {
            refresh(&mut d.lock());
        }
        return Ok(());
    }
    let started = match start() {
        Ok(v) => v,
        Err(e) => {
            clear_discovery_if_current(d, seq);
            return Err(e);
        }
    };
    let (tx, rx) = mpsc::channel::<()>();
    let until = now_ms() + DISCOVER_FOR.as_millis() as u64;
    {
        let mut slot = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
        if slot.0 != seq {
            drop(slot);
            stop(started);
            return Ok(());
        }
        slot.1 = Some(tx);
        let mut st = d.lock();
        st.yard.set_discovering(true);
        st.yard.set_discover_until(Some(until));
        if clear_error {
            st.yard.set_pair_error(None);
        }
    }
    refresh(&mut d.lock());
    let d = d.clone();
    std::thread::spawn(move || {
        let _ = rx.recv_timeout(DISCOVER_FOR);
        stop(started);
        clear_discovery_if_current(&d, seq);
    });
    Ok(())
}

/// Turns discovery on (for at most two minutes) or off, refusing external
/// requests while a pairing or re-pair flight owns the radio.
pub fn discover(d: &Shared, on: bool) -> Result<()> {
    if PAIR_IN_FLIGHT.load(Ordering::SeqCst) {
        return if on {
            Err(anyhow!("pairing is in progress"))
        } else {
            Ok(())
        };
    }
    discover_internal(d, on, on)
}

fn discover_internal(d: &Shared, on: bool, clear_error: bool) -> Result<()> {
    discover_with(
        d,
        on,
        clear_error,
        || {
            let conn = dbus::system(Duration::from_secs(5))?;
            let path = cached_or_discover_adapter(d, &conn)?;
            let mut filter: HashMap<&str, Variant<'_>> = HashMap::new();
            filter.insert("DuplicateData", Variant::from(false));
            filter.insert("Transport", Variant::from("auto"));
            // Older BlueZ versions or test fakes may omit SetDiscoveryFilter.
            let _ = call(
                &conn,
                &path,
                dbus::ADAPTER1,
                "SetDiscoveryFilter",
                &(filter,),
            );
            let path = match call(&conn, &path, dbus::ADAPTER1, "StartDiscovery", &()) {
                Ok(()) => path,
                Err(e) if format!("{e:#}").contains("UnknownObject") => {
                    d.lock().yard.set_adapter(None);
                    let p = adapter(&conn)?;
                    d.lock().yard.set_adapter(Some(p.clone()));
                    call(&conn, &p, dbus::ADAPTER1, "StartDiscovery", &())?;
                    p
                }
                Err(e) => return Err(e),
            };
            Ok((conn, path))
        },
        |(conn, path)| {
            let _ = call(&conn, &path, dbus::ADAPTER1, "StopDiscovery", &());
            drop(conn);
        },
    )
}

/// The drawer's answer to a passkey confirmation.
pub fn confirm(accept: bool) -> Result<()> {
    let ch = answer_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match ch {
        Some(ch) if ch.resolve(Some(PromptAnswer::Confirm(accept))) => Ok(()),
        _ => Err(anyhow!("no passkey is waiting")),
    }
}

/// The drawer's answer to a PIN or numeric passkey entry prompt.
pub fn submit_pin(value: Option<String>) -> Result<()> {
    let ch = answer_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let ans = match value {
        Some(v) => {
            let trimmed = v.trim().to_string();
            if trimmed.is_empty() {
                PromptAnswer::Canceled
            } else {
                PromptAnswer::Pin(trimmed)
            }
        }
        None => PromptAnswer::Canceled,
    };
    match ch {
        Some(ch) if ch.resolve(Some(ans)) => Ok(()),
        _ => Err(anyhow!("no PIN prompt is waiting")),
    }
}

/// Cancels any active pairing prompt, marks the in-flight pairing cancelled,
/// and asks BlueZ to abort `Device1.Pair`.
pub fn cancel_pair(d: &Shared) -> Result<()> {
    if PAIR_IN_FLIGHT.load(Ordering::SeqCst) {
        PAIR_CANCELED.store(true, Ordering::SeqCst);
    }
    if let Some(ch) = answer_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        ch.resolve(Some(PromptAnswer::Canceled));
    }
    let active = {
        let slot = active_pair_slot().lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().map(|a| (a.path.clone(), a.conn.clone()))
    };
    if let Some((path, conn)) = active {
        let _ = call(&conn, &path, dbus::DEVICE1, "CancelPairing", &());
    }
    update(d, |y| {
        y.set_confirm(None);
        y.set_display(None);
        y.set_pin(None);
    });
    Ok(())
}

fn looks_like_mac(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn resolve_repair_target(d: &Shared, id: &str) -> Result<(String, String, Option<String>)> {
    let found = {
        let st = d.lock();
        st.yard.devices().iter().find(|x| x.id == id).cloned()
    };
    if let Some(dev) = found {
        let Some(addr) = dev.address.clone() else {
            return Err(anyhow!("{} is not a Bluetooth device", dev.name));
        };
        let path = d.lock().yard.bt_path(&addr).map(String::from);
        return Ok((addr, dev.name, path));
    }
    let raw = id.strip_prefix("bt:").unwrap_or(id);
    let mac = raw.replace('-', ":").to_ascii_uppercase();
    if looks_like_mac(&mac) {
        let st = d.lock();
        let path = st.yard.bt_path(&mac).map(String::from);
        let name = path
            .as_deref()
            .and_then(|p| st.yard.bt_by_path(p))
            .map(|(_, n)| n)
            .unwrap_or_else(|| mac.clone());
        return Ok((mac, name, path));
    }
    Err(anyhow!("no device {id}"))
}

fn device_path_for(d: &Shared, id: &str) -> Result<(String, String, String)> {
    let found = {
        let st = d.lock();
        st.yard.devices().iter().find(|x| x.id == id).cloned()
    };
    let Some(dev) = found else {
        return Err(anyhow!("no device {id}"));
    };
    let Some(addr) = dev.address.clone() else {
        return Err(anyhow!("{} is not a Bluetooth device", dev.name));
    };
    let path = d
        .lock()
        .yard
        .bt_path(&addr)
        .map(String::from)
        .ok_or_else(|| anyhow!("BlueZ no longer knows {}", dev.name))?;
    Ok((addr, dev.name, path))
}

/// Sets `org.bluez.Device1.Trusted` on a paired device.
pub fn set_trusted(d: &Shared, id: &str, trusted: bool) -> Result<()> {
    let (_addr, _name, path) = device_path_for(d, id)?;
    let conn = dbus::system(Duration::from_secs(5))?;
    dbus::set_property(
        &conn,
        &path,
        dbus::DEVICE1,
        "Trusted",
        Variant::from(trusted),
    )
}

/// Removes a paired Bluetooth device from BlueZ (`Adapter1.RemoveDevice`).
pub fn forget(d: &Shared, id: &str) -> Result<()> {
    let (_addr, _name, path) = device_path_for(d, id)?;
    let conn = dbus::system(Duration::from_secs(5))?;
    call(
        &conn,
        adapter_of(&path)?,
        dbus::ADAPTER1,
        "RemoveDevice",
        &(OwnedObjectPath::try_from(path.as_str())?,),
    )
}

/// Removes an existing bond if BlueZ knows the device, briefly scans for it
/// to reappear, then runs the full pairing flow again. Accepts either a
/// Coupler device id (including folded base-station headsets) or a MAC address.
pub fn re_pair(d: &Shared, id: &str, auto_trust: bool) -> Result<()> {
    let _flight = PairFlightGuard::acquire()
        .ok_or_else(|| anyhow!("another pairing is already in progress"))?;
    let (addr, name, existing_path) = resolve_repair_target(d, id)?;
    let _busy = PairBusyGuard { d: d.clone() };
    update(d, |y| {
        y.set_pair_busy(Some(addr.clone()));
        y.set_pair_stage(Some(PairStage::RemovingOld));
        y.set_pair_error(None);
    });
    if is_pair_canceled() {
        return Err(anyhow!("pairing cancelled"));
    }
    if let Some(path) = existing_path {
        let removed = (|| -> Result<()> {
            let conn = dbus::system(Duration::from_secs(5))?;
            call(
                &conn,
                adapter_of(&path)?,
                dbus::ADAPTER1,
                "RemoveDevice",
                &(OwnedObjectPath::try_from(path.as_str())?,),
            )
        })();
        if let Err(e) = removed {
            let msg = format!("{e:#}");
            if !is_pair_canceled() {
                update(d, |y| {
                    y.set_pair_error(Some(PairError {
                        address: addr.clone(),
                        name: name.clone(),
                        reason: "could not remove the old pairing".into(),
                        raw: msg.clone(),
                        at: now_ms(),
                    }));
                });
            }
            return Err(if is_pair_canceled() {
                anyhow!("pairing cancelled")
            } else {
                e
            });
        }
        // Evict the pre-removal path immediately so rediscovery never matches
        // the stale entry before the system watcher processes InterfacesRemoved.
        update(d, |y| y.bluez_removed(&path));
    }
    if is_pair_canceled() {
        return Err(anyhow!("pairing cancelled"));
    }
    if let Err(e) = discover_internal(d, true, false) {
        let msg = format!("{e:#}");
        if !is_pair_canceled() {
            update(d, |y| {
                y.set_pair_error(Some(PairError {
                    address: addr.clone(),
                    name: name.clone(),
                    reason: format!("could not start discovery to rediscover {name}"),
                    raw: msg,
                    at: now_ms(),
                }));
            });
        }
        return Err(if is_pair_canceled() {
            anyhow!("pairing cancelled")
        } else {
            e
        });
    }
    let deadline = Instant::now() + REDISCOVER_WAIT;
    while Instant::now() < deadline {
        if is_pair_canceled() {
            let _ = discover_internal(d, false, false);
            return Err(anyhow!("pairing cancelled"));
        }
        if d.lock().yard.bt_path(&addr).is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = discover_internal(d, false, false);
    if is_pair_canceled() {
        return Err(anyhow!("pairing cancelled"));
    }
    if d.lock().yard.bt_path(&addr).is_none() {
        let reason =
            format!("{name} did not reappear after removing its old bond; put it in pairing mode");
        update(d, |y| {
            y.set_pair_error(Some(PairError {
                address: addr.clone(),
                name: name.clone(),
                reason: reason.clone(),
                raw: "device not rediscovered within 15s".into(),
                at: now_ms(),
            }));
        });
        return Err(anyhow!("{reason}"));
    }
    pair_inner(d, &addr, auto_trust)
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
    Canceled(String),
}

struct Agent {
    d: Shared,
    target_path: String,
}

impl Agent {
    fn is_target(&self, device: &ObjectPath<'_>) -> bool {
        device.as_str() == self.target_path
    }

    fn who(&self, device: &ObjectPath<'_>) -> (String, String) {
        self.d
            .lock()
            .yard
            .bt_by_path(device.as_str())
            .unwrap_or_else(|| (device.to_string(), "A device".into()))
    }

    fn notify_if_hidden(&self, summary: &str, body: &str) {
        let visible = self.d.lock().board_visible();
        if !visible {
            let summary = summary.to_string();
            let body = body.to_string();
            std::thread::spawn(move || {
                let mut n = crate::alerts::Notifier::new();
                let _ = n.send_with_icon(&summary, &body, 2, "bluetooth");
            });
        }
    }

    fn start_wait(&self, wait: Duration) -> (Arc<AnswerChannel>, AnswerGuard) {
        let ch = AnswerChannel::new();
        let guard = AnswerGuard {
            d: self.d.clone(),
            ch: ch.clone(),
        };
        let prev = answer_slot()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(ch.clone());
        if let Some(prev) = prev {
            prev.resolve(Some(PromptAnswer::Canceled));
        }
        let timer = ch.clone();
        std::thread::spawn(move || {
            let st = timer.state.lock().unwrap_or_else(|e| e.into_inner());
            let (st, res) = timer
                .cv
                .wait_timeout_while(st, wait, |s| !s.done && s.result.is_none())
                .unwrap_or_else(|e| e.into_inner());
            let timed_out = res.timed_out() && !st.done && st.result.is_none();
            drop(st);
            if timed_out {
                timer.resolve(None);
            }
        });
        (ch, guard)
    }

    fn show(&self, device: &ObjectPath<'_>, code: String, entered: u16) {
        let (address, name) = self.who(device);
        update(&self.d, |y| {
            y.set_pair_stage(Some(PairStage::DisplayingCode));
            y.set_display(Some(Confirm {
                address,
                name,
                passkey: code,
                entered,
                deadline_ms: None,
            }));
        });
        refresh(&mut self.d.lock());
    }
}

fn pin_notice(name: &str) -> (String, &'static str) {
    (
        format!("Bluetooth PIN for {name}"),
        "Enter the PIN in Coupler.",
    )
}

fn passkey_notice(name: &str) -> (String, &'static str) {
    (
        format!("Bluetooth passkey for {name}"),
        "Enter the 6-digit passkey in Coupler.",
    )
}

fn confirm_notice(name: &str, formatted: &str) -> (String, String) {
    (
        format!("Confirm passkey for {name}"),
        format!("Confirm {formatted} in Coupler."),
    )
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    async fn release(&self) {}

    async fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, AgentError> {
        if !self.is_target(&device) {
            return Err(AgentError::Rejected("unexpected device".into()));
        }
        if is_pair_canceled() {
            return Err(AgentError::Canceled("cancelled in the drawer".into()));
        }
        let (address, name) = self.who(&device);
        let (ch, guard) = self.start_wait(PIN_WAIT);
        let deadline_ms = now_ms() + PIN_WAIT.as_millis() as u64;
        update(&self.d, |y| {
            y.set_pair_stage(Some(PairStage::AwaitingPin));
            y.set_pin(Some(PinPrompt {
                address,
                name: name.clone(),
                numeric_only: false,
                deadline_ms: Some(deadline_ms),
            }));
        });
        refresh(&mut self.d.lock());
        let (summary, body) = pin_notice(&name);
        self.notify_if_hidden(&summary, body);
        let answer = WaitAnswer(ch).await;
        drop(guard);
        match answer {
            Some(PromptAnswer::Pin(pin)) if pin.is_ascii() && (1..=16).contains(&pin.len()) => {
                Ok(pin)
            }
            Some(PromptAnswer::Pin(_)) => Err(AgentError::Rejected(
                "PIN must be 1 to 16 ASCII characters".into(),
            )),
            Some(PromptAnswer::Canceled) | Some(PromptAnswer::Confirm(false)) => {
                Err(AgentError::Canceled("cancelled in the drawer".into()))
            }
            _ => Err(AgentError::Canceled("nobody answered".into())),
        }
    }

    async fn display_pin_code(&self, device: ObjectPath<'_>, pincode: String) {
        if !self.is_target(&device) {
            return;
        }
        self.show(&device, pincode, 0);
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, AgentError> {
        if !self.is_target(&device) {
            return Err(AgentError::Rejected("unexpected device".into()));
        }
        if is_pair_canceled() {
            return Err(AgentError::Canceled("cancelled in the drawer".into()));
        }
        let (address, name) = self.who(&device);
        let (ch, guard) = self.start_wait(PIN_WAIT);
        let deadline_ms = now_ms() + PIN_WAIT.as_millis() as u64;
        update(&self.d, |y| {
            y.set_pair_stage(Some(PairStage::AwaitingPin));
            y.set_pin(Some(PinPrompt {
                address,
                name: name.clone(),
                numeric_only: true,
                deadline_ms: Some(deadline_ms),
            }));
        });
        refresh(&mut self.d.lock());
        let (summary, body) = passkey_notice(&name);
        self.notify_if_hidden(&summary, body);
        let answer = WaitAnswer(ch).await;
        drop(guard);
        match answer {
            Some(PromptAnswer::Pin(raw)) => raw
                .parse::<u32>()
                .ok()
                .filter(|v| *v <= 999_999)
                .ok_or_else(|| AgentError::Rejected("passkey must be 000000 to 999999".into())),
            Some(PromptAnswer::Canceled) | Some(PromptAnswer::Confirm(false)) => {
                Err(AgentError::Canceled("cancelled in the drawer".into()))
            }
            _ => Err(AgentError::Canceled("nobody answered".into())),
        }
    }

    async fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, entered: u16) {
        if !self.is_target(&device) {
            return;
        }
        self.show(&device, format!("{passkey:06}"), entered);
    }

    async fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> Result<(), AgentError> {
        if !self.is_target(&device) {
            return Err(AgentError::Rejected("unexpected device".into()));
        }
        if is_pair_canceled() {
            return Err(AgentError::Canceled("cancelled in the drawer".into()));
        }
        let (address, name) = self.who(&device);
        let formatted = format!("{passkey:06}");
        let (ch, guard) = self.start_wait(CONFIRM_WAIT);
        let deadline_ms = now_ms() + CONFIRM_WAIT.as_millis() as u64;
        update(&self.d, |y| {
            y.set_pair_stage(Some(PairStage::AwaitingConfirm));
            y.set_confirm(Some(Confirm {
                address,
                name: name.clone(),
                passkey: formatted.clone(),
                entered: 0,
                deadline_ms: Some(deadline_ms),
            }));
        });
        refresh(&mut self.d.lock());
        let (summary, body) = confirm_notice(&name, &formatted);
        self.notify_if_hidden(&summary, &body);
        let answer = WaitAnswer(ch).await;
        drop(guard);
        match answer {
            Some(PromptAnswer::Confirm(true)) => Ok(()),
            Some(PromptAnswer::Confirm(false)) => {
                Err(AgentError::Rejected("rejected in the drawer".into()))
            }
            Some(PromptAnswer::Canceled) => {
                Err(AgentError::Canceled("cancelled in the drawer".into()))
            }
            _ => Err(AgentError::Canceled("nobody answered".into())),
        }
    }

    /// Just Works: accepted only for the device Coupler is actively pairing.
    async fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), AgentError> {
        if is_pair_canceled() {
            return Err(AgentError::Canceled("cancelled in the drawer".into()));
        }
        if self.is_target(&device) {
            Ok(())
        } else {
            Err(AgentError::Rejected("unexpected device".into()))
        }
    }

    async fn authorize_service(
        &self,
        device: ObjectPath<'_>,
        _uuid: String,
    ) -> Result<(), AgentError> {
        if self.is_target(&device) || self.d.lock().yard.bt_trusted_by_path(device.as_str()) {
            Ok(())
        } else {
            Err(AgentError::Rejected("untrusted service".into()))
        }
    }

    async fn cancel(&self) {
        let ch = answer_slot()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(ch) = ch {
            ch.resolve(Some(PromptAnswer::Canceled));
        }
    }
}

fn friendly_pair_error(raw: &str) -> String {
    if raw.contains("AlreadyExists") {
        "it is paired already".into()
    } else if raw.contains("AuthenticationRejected") || raw.contains("AuthenticationCanceled") {
        "pairing was rejected or cancelled".into()
    } else if raw.contains("AuthenticationTimeout") {
        "authentication timed out before a code was entered".into()
    } else if raw.contains("AuthenticationFailed") {
        "PIN or passkey did not match".into()
    } else if raw.contains("ConnectionAttemptFailed")
        || raw.contains("Page Timeout")
        || raw.contains("br-connection-page-timeout")
    {
        "it did not answer; confirm it is in pairing mode and disconnected from other hosts".into()
    } else if raw.contains("InProgress") {
        "another pairing is already running".into()
    } else if raw.contains("NotReady") {
        "Bluetooth adapter is powered off".into()
    } else {
        raw.to_string()
    }
}

/// Pairs, optionally trusts, and connects the device at `address` on ONE
/// system-bus connection so BlueZ routes `Agent1` prompts to Coupler without
/// hijacking the desktop's default agent.
pub fn pair(d: &Shared, address: &str, auto_trust: bool) -> Result<()> {
    let _flight = PairFlightGuard::acquire()
        .ok_or_else(|| anyhow!("another pairing is already in progress"))?;
    let _busy = PairBusyGuard { d: d.clone() };
    pair_inner(d, address, auto_trust)
}

fn pair_inner(d: &Shared, address: &str, auto_trust: bool) -> Result<()> {
    if is_pair_canceled() {
        return Err(anyhow!("pairing cancelled"));
    }
    let addr = address.to_ascii_uppercase();
    let (path, name) = {
        let st = d.lock();
        let path = st
            .yard
            .bt_path(&addr)
            .map(String::from)
            .ok_or_else(|| anyhow!("BlueZ no longer sees {addr}"))?;
        let name = st
            .yard
            .bt_by_path(&path)
            .map(|(_, n)| n)
            .unwrap_or_else(|| addr.clone());
        (path, name)
    };
    // Pause discovery before bonding so the UB500's single radio is free.
    let _ = discover_internal(d, false, false);
    let started = Instant::now();
    update(d, |y| {
        y.set_pair_busy(Some(addr.clone()));
        y.set_pair_stage(Some(PairStage::Connecting));
        y.set_pair_error(None);
    });
    refresh(&mut d.lock());
    let r = (|| -> Result<()> {
        if is_pair_canceled() {
            return Err(anyhow!("pairing cancelled"));
        }
        let agent_conn = zbus::block_on(
            zbus::connection::Builder::system()
                .method_timeout(Duration::from_secs(65))
                .serve_at(
                    AGENT_PATH,
                    Agent {
                        d: d.clone(),
                        target_path: path.clone(),
                    },
                )
                .build(),
        )?;
        *active_pair_slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(ActivePair {
            path: path.clone(),
            conn: agent_conn.clone(),
        });
        if is_pair_canceled() {
            return Err(anyhow!("pairing cancelled"));
        }
        let agent_obj = OwnedObjectPath::try_from(AGENT_PATH)?;
        let res = zbus::block_on(async {
            call_async(
                &agent_conn,
                "/org/bluez",
                "org.bluez.AgentManager1",
                "RegisterAgent",
                &(agent_obj.clone(), "KeyboardDisplay"),
            )
            .await?;
            let pair_res = if is_pair_canceled() {
                Err(anyhow!("pairing cancelled"))
            } else {
                call_async(&agent_conn, &path, dbus::DEVICE1, "Pair", &()).await
            };
            let _ = call_async(
                &agent_conn,
                "/org/bluez",
                "org.bluez.AgentManager1",
                "UnregisterAgent",
                &(agent_obj,),
            )
            .await;
            pair_res
        });
        *active_pair_slot().lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(ch) = answer_slot()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            ch.resolve(Some(PromptAnswer::Canceled));
        }
        res?;
        if is_pair_canceled() {
            return Err(anyhow!("pairing cancelled"));
        }
        if auto_trust {
            update(d, |y| y.set_pair_stage(Some(PairStage::Trusting)));
            refresh(&mut d.lock());
            dbus::set_property(
                &agent_conn,
                &path,
                dbus::DEVICE1,
                "Trusted",
                Variant::from(true),
            )?;
        }
        if is_pair_canceled() {
            return Err(anyhow!("pairing cancelled"));
        }
        update(d, |y| y.set_pair_stage(Some(PairStage::PostConnect)));
        refresh(&mut d.lock());
        crate::system::connect(&path, true)?;
        crate::system::refresh_diagnostics(d);
        Ok(())
    })();
    *active_pair_slot().lock().unwrap_or_else(|e| e.into_inner()) = None;
    let err_info = if is_pair_canceled() {
        None
    } else {
        r.as_ref().err().map(|e| {
            let raw = format!("{e:#}");
            let reason = friendly_pair_error(&raw);
            (raw, reason)
        })
    };
    if let Some((raw, reason)) = err_info {
        update(d, |y| {
            y.set_pair_error(Some(PairError {
                address: addr.clone(),
                name: name.clone(),
                reason,
                raw,
                at: now_ms(),
            }));
        });
    }
    if let Err(ref e) = r
        && !is_pair_canceled()
    {
        eprintln!(
            "coupler: pairing {addr} failed after {}s: {e:#}",
            started.elapsed().as_secs()
        );
    }
    if is_pair_canceled() && r.is_err() {
        return Err(anyhow!("pairing cancelled"));
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_channel_resolves_confirm_and_pin() {
        let ch = AnswerChannel::new();
        let ch_tx = ch.clone();
        let t = std::thread::spawn(move || {
            assert!(ch_tx.resolve(Some(PromptAnswer::Confirm(true))));
            assert!(!ch_tx.resolve(Some(PromptAnswer::Confirm(false))));
        });
        let got = zbus::block_on(WaitAnswer(ch));
        t.join().unwrap();
        assert_eq!(got, Some(PromptAnswer::Confirm(true)));

        let ch = AnswerChannel::new();
        assert!(ch.resolve(Some(PromptAnswer::Pin("0000".into()))));
        assert_eq!(
            zbus::block_on(WaitAnswer(ch)),
            Some(PromptAnswer::Pin("0000".into()))
        );
    }

    #[test]
    fn answer_guard_clears_only_active_slot() {
        let d = crate::daemon::test_shared();
        let confirm = || Confirm {
            address: "AA:BB:CC:DD:EE:FF".into(),
            name: "Pad".into(),
            passkey: "123456".into(),
            ..Default::default()
        };

        let old = AnswerChannel::new();
        let cur = AnswerChannel::new();
        *answer_slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(cur.clone());
        d.lock().yard.set_confirm(Some(confirm()));
        drop(AnswerGuard {
            d: d.clone(),
            ch: old,
        });
        assert!(
            answer_slot()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
        );
        assert!(d.lock().yard.pairing().confirm.is_some());

        drop(AnswerGuard {
            d: d.clone(),
            ch: cur,
        });
        assert!(
            answer_slot()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
        );
        assert!(d.lock().yard.pairing().confirm.is_none());
    }

    #[test]
    fn discover_off_and_error_clear_discovering() {
        let d = crate::daemon::test_shared();
        let (stop_tx, stop_rx) = mpsc::channel();
        d.lock().yard.set_discovering(true);
        discover_with(&d, false, false, || Ok(()), |_| {}).unwrap();
        assert!(!d.lock().yard.discovering());

        {
            let mut slot = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
            slot.1 = Some(stop_tx);
        }
        d.lock().yard.set_discovering(true);
        let err =
            discover_with(&d, true, true, || Err::<(), _>(anyhow!("boom")), |_| {}).unwrap_err();
        assert!(err.to_string().contains("boom"));
        assert!(stop_rx.try_recv().is_ok());
        assert!(!d.lock().yard.discovering());
    }

    #[test]
    fn pair_flight_cancels_and_blocks_external_discover() {
        let d = crate::daemon::test_shared();
        let flight = PairFlightGuard::acquire().unwrap();
        assert!(!is_pair_canceled());
        assert!(discover(&d, true).is_err());
        assert!(discover(&d, false).is_ok());
        cancel_pair(&d).unwrap();
        assert!(is_pair_canceled());
        drop(flight);
        assert!(!is_pair_canceled());
    }

    #[test]
    fn resolve_repair_target_handles_headset_mac_and_unknown() {
        use coupler_core::sources::BtDevice;
        let d = crate::daemon::test_shared();
        {
            let mut st = d.lock();
            st.yard.set_config(coupler_core::config::Config {
                headset: coupler_core::config::HeadsetConfig {
                    bluetooth: Some("28:9A:4B:3D:60:CB".into()),
                    ..Default::default()
                },
                ..Default::default()
            });
            st.yard.bluez_reset(
                vec![
                    BtDevice {
                        path: "/org/bluez/hci0/dev_28_9A_4B_3D_60_CB".into(),
                        address: "28:9A:4B:3D:60:CB".into(),
                        name: "Arctis Nova Pro".into(),
                        paired: true,
                        ..Default::default()
                    },
                    BtDevice {
                        path: "/org/bluez/hci0/dev_C4_11_22_33_44_55".into(),
                        address: "C4:11:22:33:44:55".into(),
                        name: "MX Keys S".into(),
                        paired: false,
                        ..Default::default()
                    },
                ],
                vec![("/org/bluez/hci0".into(), true)],
            );
            st.yard.base_station(Some("Arctis Nova Pro"));
            st.yard.refresh(1);
        }

        let (addr, name, path) = resolve_repair_target(&d, "hid:1038:12e0").unwrap();
        assert_eq!(addr, "28:9A:4B:3D:60:CB");
        assert_eq!(name, "Arctis Nova Pro");
        assert_eq!(
            path.as_deref(),
            Some("/org/bluez/hci0/dev_28_9A_4B_3D_60_CB")
        );

        let (addr, name, path) = resolve_repair_target(&d, "c4:11:22:33:44:55").unwrap();
        assert_eq!(addr, "C4:11:22:33:44:55");
        assert_eq!(name, "MX Keys S");
        assert_eq!(
            path.as_deref(),
            Some("/org/bluez/hci0/dev_C4_11_22_33_44_55")
        );

        let (addr, name, path) = resolve_repair_target(&d, "bt:aa:bb:cc:dd:ee:ff").unwrap();
        assert_eq!(addr, "AA:BB:CC:DD:EE:FF");
        assert_eq!(name, "AA:BB:CC:DD:EE:FF");
        assert_eq!(path, None);

        assert!(resolve_repair_target(&d, "not-a-device").is_err());
    }

    #[test]
    fn notification_bodies_exclude_untrusted_device_names() {
        let evil = "Pad <a href='https://x'>click</a>";
        let (s, b) = pin_notice(evil);
        assert!(s.contains(evil));
        assert!(!b.contains('<') && !b.contains(evil));
        let (s, b) = passkey_notice(evil);
        assert!(s.contains(evil));
        assert!(!b.contains('<') && !b.contains(evil));
        let (s, b) = confirm_notice(evil, "123456");
        assert!(s.contains(evil));
        assert!(!b.contains('<') && !b.contains(evil));
        assert!(b.contains("123456"));
    }

    #[test]
    fn agent_pins_target_path() {
        let d = crate::daemon::test_shared();
        let agent = Agent {
            d,
            target_path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".into(),
        };
        let target = ObjectPath::try_from("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF").unwrap();
        let foreign = ObjectPath::try_from("/org/bluez/hci0/dev_11_22_33_44_55_66").unwrap();
        assert!(agent.is_target(&target));
        assert!(!agent.is_target(&foreign));
    }
}
