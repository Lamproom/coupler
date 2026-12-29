//! The system-bus watcher: BlueZ for Bluetooth devices and their
//! connections, UPower for batteries. Both announce every change, so nothing
//! here polls: one thread reads everything at the start (and again when
//! either service restarts), then follows their signals.

use crate::daemon::{Shared, update};
use crate::dbus;
use anyhow::{Result, anyhow};
use coupler_core::model::AdapterState;
use coupler_core::sources::{self, BtDevice, UpDevice, Value};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use zbus::{Connection, Message};

// Exceeds bt-dongle-watchdog's 25s pre-replug delay plus replug recovery margin.
const FIRMWARE_STUCK_GRACE: Duration = Duration::from_secs(50);

static BLUEZ_RUNNING: AtomicBool = AtomicBool::new(false);
static FAULT_NOTIFIED: AtomicBool = AtomicBool::new(false);
static STUCK_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
static STUCK_TIMER_ARMED: AtomicBool = AtomicBool::new(false);

/// Resets firmware-stuck grace tracking when the user triggers a dongle reset.
pub fn note_adapter_reset() {
    *STUCK_SINCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    FAULT_NOTIFIED.store(false, Ordering::SeqCst);
}

/// Reads HCI link roles and sysfs adapter health off the daemon lock.
pub fn refresh_diagnostics(d: &Shared) {
    let (adapter_path, powered) = {
        let st = d.lock();
        (
            st.yard.adapter().map(String::from),
            st.yard.snapshot().bluetooth,
        )
    };
    let links = crate::hci::read_links(adapter_path.as_deref());
    let mut health = crate::hci::probe_adapter(
        adapter_path.as_deref(),
        powered,
        BLUEZ_RUNNING.load(Ordering::SeqCst),
    );
    let raw_stuck = health.state == AdapterState::FirmwareStuck;
    let (confirmed_stuck, recheck_in) = {
        let mut since = STUCK_SINCE.lock().unwrap_or_else(|e| e.into_inner());
        crate::hci::confirm_firmware_stuck(
            raw_stuck,
            &mut since,
            Instant::now(),
            FIRMWARE_STUCK_GRACE,
        )
    };
    if raw_stuck && !confirmed_stuck {
        health.state = AdapterState::Missing;
        health.detail = Some("Waiting for UB500 controller to register with BlueZ...".into());
        health.can_reset_ub500 = false;
    }
    let healthy = health.state == AdapterState::Healthy;
    update(d, |y| {
        y.set_hci_links(links);
        y.set_adapter_health(Some(health));
    });
    if let Some(wait) = recheck_in
        && !STUCK_TIMER_ARMED.swap(true, Ordering::SeqCst)
    {
        let d2 = d.clone();
        std::thread::spawn(move || {
            std::thread::sleep(wait + Duration::from_millis(250));
            STUCK_TIMER_ARMED.store(false, Ordering::SeqCst);
            refresh_diagnostics(&d2);
        });
    }
    if confirmed_stuck && !FAULT_NOTIFIED.swap(true, Ordering::SeqCst) {
        let mut n = crate::alerts::Notifier::new();
        let _ = n.send_with_icon(
            "UB500 Bluetooth firmware stuck",
            "USB 2357:0604 is present with no BlueZ controller. Open Coupler to reset it.",
            2,
            "dialog-warning",
        );
    } else if healthy {
        FAULT_NOTIFIED.store(false, Ordering::SeqCst);
    }
}

/// Reads every Bluetooth device and adapter. `None` when BlueZ is not on
/// the bus.
fn load_bluez(conn: &Connection, d: &Shared) -> Option<String> {
    let Some(owner) = dbus::owner(conn, dbus::BLUEZ) else {
        BLUEZ_RUNNING.store(false, Ordering::SeqCst);
        update(d, |y| y.bluez_gone());
        refresh_diagnostics(d);
        return None;
    };
    BLUEZ_RUNNING.store(true, Ordering::SeqCst);
    match dbus::managed_objects(conn) {
        Ok(objects) => {
            let mut devices = vec![];
            let mut adapters = vec![];
            for (path, ifaces) in &objects {
                if let Some(dev) = ifaces.get(dbus::DEVICE1)
                    && let Some(b) = BtDevice::parse(path, dev, ifaces.get(dbus::BATTERY1))
                {
                    devices.push(b);
                }
                if let Some(a) = ifaces.get(dbus::ADAPTER1) {
                    adapters.push((
                        path.clone(),
                        a.get("Powered").and_then(Value::as_bool).unwrap_or(false),
                    ));
                }
            }
            let powered = if adapters.is_empty() {
                None
            } else {
                Some(adapters.iter().any(|(_, p)| *p))
            };
            let adapter = adapters
                .iter()
                .map(|(p, _)| p.as_str())
                .min()
                .map(String::from);
            update(d, |y| {
                y.bluez_reset(devices, powered);
                y.set_adapter(adapter);
            });
            refresh_diagnostics(d);
        }
        Err(e) => eprintln!("coupler: BlueZ: {e:#}"),
    }
    Some(owner)
}

/// Reads every UPower battery. `None` when UPower is not on the bus.
fn load_upower(conn: &Connection, d: &Shared) -> Option<String> {
    // UPower starts on demand; asking for its devices starts it.
    match dbus::upower_devices(conn) {
        Ok(list) => {
            let devices = list
                .into_iter()
                .map(|(p, props)| UpDevice::parse(&p, &props))
                .collect();
            update(d, |y| y.upower_reset(devices));
        }
        Err(e) => {
            eprintln!("coupler: UPower: {e:#}");
            update(d, |y| y.upower_reset(vec![]));
        }
    }
    dbus::owner(conn, dbus::UPOWER)
}

struct Owners {
    bluez: Option<String>,
    upower: Option<String>,
}

fn handle(conn: &Connection, d: &Shared, m: &Message, owners: &mut Owners) {
    let h = m.header();
    let member = h
        .member()
        .map(|x| x.as_str().to_string())
        .unwrap_or_default();
    let path = h.path().map(|p| p.as_str().to_string()).unwrap_or_default();
    let sender = h.sender().map(|s| s.as_str().to_string());
    let from = |owner: &Option<String>| owner.is_some() && sender == *owner;
    match member.as_str() {
        "NameOwnerChanged" => {
            let Some((name, _old, new)) = dbus::name_owner_changed(m) else {
                return;
            };
            if name == dbus::BLUEZ {
                if new.is_empty() {
                    owners.bluez = None;
                    BLUEZ_RUNNING.store(false, Ordering::SeqCst);
                    update(d, |y| y.bluez_gone());
                    refresh_diagnostics(d);
                } else {
                    owners.bluez = load_bluez(conn, d);
                }
            } else if name == dbus::UPOWER {
                if new.is_empty() {
                    owners.upower = None;
                    update(d, |y| y.upower_reset(vec![]));
                } else {
                    owners.upower = load_upower(conn, d);
                }
            }
        }
        "PropertiesChanged" if path.starts_with("/org/bluez") && from(&owners.bluez) => {
            let Some((iface, changed, invalidated)) = dbus::properties_changed(m) else {
                return;
            };
            match iface.as_str() {
                dbus::DEVICE1 => {
                    let discovering = d.lock().yard.discovering();
                    if BtDevice::affects(&changed, &invalidated, discovering) {
                        let conn_changed = changed.contains_key("Connected");
                        let rssi_invalidated = !changed.contains_key("RSSI")
                            && invalidated.iter().any(|k| k == "RSSI");
                        update(d, |y| {
                            if !changed.is_empty() {
                                y.bluez_changed(&path, &changed);
                            }
                            if rssi_invalidated {
                                y.bluez_invalidated(&path, &invalidated);
                            }
                        });
                        if conn_changed {
                            // Delay slightly so BlueZ/HCI settles link role after connect.
                            let d2 = d.clone();
                            std::thread::spawn(move || {
                                std::thread::sleep(Duration::from_millis(400));
                                refresh_diagnostics(&d2);
                            });
                        }
                    }
                }
                dbus::BATTERY1 => {
                    if let Some(p) = sources::battery_percent(&changed) {
                        update(d, |y| y.bluez_battery(&path, Some(p)));
                    }
                }
                dbus::ADAPTER1 => {
                    if let Some(on) = changed.get("Powered").and_then(Value::as_bool) {
                        update(d, |y| y.adapter_powered(on));
                        refresh_diagnostics(d);
                    }
                }
                _ => {}
            }
        }
        "PropertiesChanged" if from(&owners.upower) => {
            if let Some((iface, changed, _)) = dbus::properties_changed(m)
                && iface == dbus::UPOWER_DEVICE
            {
                update(d, |y| y.upower_changed(&path, &changed));
            }
        }
        "InterfacesAdded" if from(&owners.bluez) => {
            let Some((obj, ifaces)) = dbus::interfaces_added(m) else {
                return;
            };
            if let Some(dev) = ifaces.get(dbus::DEVICE1) {
                if let Some(b) = BtDevice::parse(&obj, dev, ifaces.get(dbus::BATTERY1)) {
                    update(d, |y| y.bluez_device(b));
                }
            } else if let Some(bat) = ifaces.get(dbus::BATTERY1) {
                let p = sources::battery_percent(bat);
                update(d, |y| y.bluez_battery(&obj, p));
            }
            if let Some(a) = ifaces.get(dbus::ADAPTER1) {
                let on = a.get("Powered").and_then(Value::as_bool).unwrap_or(false);
                update(d, |y| {
                    if y.adapter().is_none_or(|cur| obj.as_str() < cur) {
                        y.set_adapter(Some(obj.clone()));
                    }
                    y.adapter_powered(on);
                });
                refresh_diagnostics(d);
            }
        }
        "InterfacesRemoved" if from(&owners.bluez) => {
            let Some((obj, ifaces)) = dbus::interfaces_removed(m) else {
                return;
            };
            if ifaces.iter().any(|i| i == dbus::DEVICE1) {
                update(d, |y| y.bluez_removed(&obj));
            } else if ifaces.iter().any(|i| i == dbus::BATTERY1) {
                update(d, |y| y.bluez_battery(&obj, None));
            }
            if ifaces.iter().any(|i| i == dbus::ADAPTER1) {
                // The adapter went: reread what is left.
                owners.bluez = load_bluez(conn, d);
            }
        }
        "DeviceAdded" if from(&owners.upower) => {
            if let Some(p) = dbus::object_path(m)
                && let Ok(props) = dbus::get_all(conn, dbus::UPOWER, &p, dbus::UPOWER_DEVICE)
            {
                let dev = UpDevice::parse(&p, &props);
                update(d, |y| y.upower_device(dev));
            }
        }
        "DeviceRemoved" if from(&owners.upower) => {
            if let Some(p) = dbus::object_path(m) {
                update(d, |y| y.upower_removed(&p));
            }
        }
        _ => {}
    }
}

fn watch(d: &Shared) -> Result<()> {
    let conn = dbus::system(Duration::from_secs(5))?;
    // Subscribe before reading, so nothing that changes in between is lost.
    let mut streams = dbus::subscribe_all(&conn, dbus::rules()?)?;
    let mut owners = Owners {
        bluez: load_bluez(&conn, d),
        upower: load_upower(&conn, d),
    };
    let mut next = 0;
    while let Some(m) = dbus::next_signal(&mut streams, &mut next) {
        handle(&conn, d, &m, &mut owners);
    }
    Err(anyhow!("the system bus closed"))
}

pub fn run(d: Shared) {
    loop {
        if let Err(e) = watch(&d) {
            eprintln!("coupler: system bus: {e:#}");
        }
        BLUEZ_RUNNING.store(false, Ordering::SeqCst);
        update(&d, |y| {
            y.bluez_gone();
            y.upower_reset(vec![]);
        });
        refresh_diagnostics(&d);
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// Connects or disconnects a Bluetooth device by its object path. Its own
/// connection, so a slow connect holds up nothing else.
pub fn connect(path: &str, on: bool) -> Result<()> {
    let conn = dbus::system(coupler_core::protocol::BLUETOOTH_WAIT)?;
    let method = if on { "Connect" } else { "Disconnect" };
    dbus::device_call(&conn, path, method).map_err(|e| {
        let text = format!("{e:#}");
        // BlueZ's errors are terse; say what they mean.
        let why = if text.contains("Page Timeout") || text.contains("br-connection-page-timeout") {
            "it did not answer; is it on and in range?"
        } else if text.contains("NotReady") {
            "Bluetooth is off"
        } else if text.contains("InProgress") {
            "it is already connecting"
        } else if text.contains("AlreadyConnected") {
            return anyhow!("it is already connected");
        } else {
            return anyhow!("{text}");
        };
        anyhow!("{why} ({text})")
    })
}
