//! Pairing from the drawer: discovery while the Pair tab is open, and
//! Pair, Trust and Connect in one step with Coupler's own BlueZ agent
//! (`org.bluez.Agent1`), registered only while a pairing runs so it never
//! stands in for another program's agent.
//!
//! Each piece has its own system-bus connection: BlueZ ties discovery to
//! the connection that started it (closing it stops discovery), and the
//! agent blocks while it waits for an answer from the drawer.

use crate::daemon::{Shared, refresh, update};
use crate::dbus;
use anyhow::{Result, anyhow};
use coupler_core::model::Confirm;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use zbus::Connection;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};

const AGENT_PATH: &str = "/io/github/nathanielinman/coupler/agent";
/// Discovery stops on its own after this, even if the drawer never says.
const DISCOVER_FOR: Duration = Duration::from_secs(120);
/// How long a passkey waits for an answer.
const CONFIRM_WAIT: Duration = Duration::from_secs(30);

/// The discovery that runs (generation counter and stop sender).
static DISCOVERY: Mutex<(u64, Option<mpsc::Sender<()>>)> = Mutex::new((0, None));
/// Where the drawer's answer to a passkey goes.
static ANSWER: OnceLock<Mutex<Option<mpsc::Sender<bool>>>> = OnceLock::new();

fn answer_slot() -> &'static Mutex<Option<mpsc::Sender<bool>>> {
    ANSWER.get_or_init(|| Mutex::new(None))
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

fn call<B>(conn: &Connection, path: &str, iface: &str, method: &str, body: &B) -> Result<()>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
{
    zbus::block_on(conn.call_method(Some(dbus::BLUEZ), path, Some(iface), method, body))?;
    Ok(())
}

/// Turns discovery on (for at most two minutes) or off.
pub fn discover(d: &Shared, on: bool) -> Result<()> {
    let mut slot = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
    slot.0 += 1;
    let seq = slot.0;
    if let Some(stop) = slot.1.take() {
        let _ = stop.send(());
    }
    if !on {
        return Ok(());
    }
    let conn = dbus::system(Duration::from_secs(5))?;
    let path = adapter(&conn)?;
    call(&conn, &path, dbus::ADAPTER1, "StartDiscovery", &())?;
    let (tx, rx) = mpsc::channel::<()>();
    slot.1 = Some(tx);
    update(d, |y| y.set_discovering(true));
    refresh(&mut d.lock());
    let d = d.clone();
    std::thread::spawn(move || {
        let _ = rx.recv_timeout(DISCOVER_FOR);
        let _ = call(&conn, &path, dbus::ADAPTER1, "StopDiscovery", &());
        drop(conn);
        let mut slot = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
        // A newer discovery took over: it owns the flag now.
        if slot.0 != seq {
            return;
        }
        slot.1 = None;
        drop(slot);
        update(&d, |y| y.set_discovering(false));
        refresh(&mut d.lock());
    });
    Ok(())
}

/// The drawer's answer to a passkey.
pub fn confirm(accept: bool) -> Result<()> {
    let slot = answer_slot().lock().unwrap_or_else(|e| e.into_inner());
    match slot.as_ref() {
        Some(tx) if tx.send(accept).is_ok() => Ok(()),
        _ => Err(anyhow!("no passkey is waiting")),
    }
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
}

impl Agent {
    fn who(&self, device: &ObjectPath<'_>) -> (String, String) {
        self.d
            .lock()
            .yard
            .bt_by_path(device.as_str())
            .unwrap_or_else(|| (device.to_string(), "A device".into()))
    }

    fn show(&self, device: &ObjectPath<'_>, code: String) {
        let (address, name) = self.who(device);
        update(&self.d, |y| {
            y.set_display(Some(Confirm {
                address,
                name,
                passkey: code,
            }))
        });
        refresh(&mut self.d.lock());
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    async fn release(&self) {}

    async fn request_pin_code(&self, _device: ObjectPath<'_>) -> Result<String, AgentError> {
        Err(AgentError::Rejected("Coupler cannot type a PIN".into()))
    }

    async fn display_pin_code(&self, device: ObjectPath<'_>, pincode: String) {
        self.show(&device, pincode);
    }

    async fn request_passkey(&self, _device: ObjectPath<'_>) -> Result<u32, AgentError> {
        Err(AgentError::Rejected("Coupler cannot type a passkey".into()))
    }

    async fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, _entered: u16) {
        self.show(&device, format!("{passkey:06}"));
    }

    /// The one question: does the device show this passkey? It waits for
    /// the drawer (blocking this connection, which serves only the agent).
    async fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> Result<(), AgentError> {
        let (address, name) = self.who(&device);
        let (tx, rx) = mpsc::channel();
        *answer_slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        update(&self.d, |y| {
            y.set_confirm(Some(Confirm {
                address,
                name,
                passkey: format!("{passkey:06}"),
            }))
        });
        refresh(&mut self.d.lock());
        let answer = rx.recv_timeout(CONFIRM_WAIT);
        *answer_slot().lock().unwrap_or_else(|e| e.into_inner()) = None;
        update(&self.d, |y| y.set_confirm(None));
        refresh(&mut self.d.lock());
        match answer {
            Ok(true) => Ok(()),
            Ok(false) => Err(AgentError::Rejected("rejected in the drawer".into())),
            Err(_) => Err(AgentError::Canceled("nobody answered".into())),
        }
    }

    /// Pairing was asked for from the drawer, so it is authorized.
    async fn request_authorization(&self, _device: ObjectPath<'_>) {}

    async fn authorize_service(&self, _device: ObjectPath<'_>, _uuid: String) {}

    async fn cancel(&self) {
        if let Some(tx) = answer_slot()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = tx.send(false);
        }
    }
}

/// Pairs, trusts and connects the device at `address`, with the agent
/// registered for the length of it.
pub fn pair(d: &Shared, address: &str) -> Result<()> {
    let path = d
        .lock()
        .yard
        .bt_path(address)
        .map(String::from)
        .ok_or_else(|| anyhow!("BlueZ no longer sees {address}"))?;
    let started = Instant::now();
    update(d, |y| y.set_pair_busy(Some(address.to_ascii_uppercase())));
    refresh(&mut d.lock());
    let r = (|| -> Result<()> {
        let agent = zbus::block_on(
            zbus::connection::Builder::system()?
                .serve_at(AGENT_PATH, Agent { d: d.clone() })?
                .build(),
        )?;
        call(
            &agent,
            "/org/bluez",
            "org.bluez.AgentManager1",
            "RegisterAgent",
            &(OwnedObjectPath::try_from(AGENT_PATH)?, "KeyboardDisplay"),
        )?;
        let work = dbus::system(Duration::from_secs(60))?;
        let r = call(&work, &path, dbus::DEVICE1, "Pair", &())
            .map_err(|e| {
                let t = format!("{e:#}");
                if t.contains("AlreadyExists") {
                    return anyhow!("it is paired already");
                }
                if t.contains("AuthenticationRejected") || t.contains("AuthenticationCanceled") {
                    return anyhow!("the passkey was not confirmed");
                }
                if t.contains("ConnectionAttemptFailed") || t.contains("Page Timeout") {
                    return anyhow!("it did not answer; is it in pairing mode?");
                }
                anyhow!("{t}")
            })
            .and_then(|_| {
                call(
                    &work,
                    &path,
                    "org.freedesktop.DBus.Properties",
                    "Set",
                    &(dbus::DEVICE1, "Trusted", Value::from(true)),
                )
            })
            .and_then(|_| crate::system::connect(&path, true));
        let _ = call(
            &agent,
            "/org/bluez",
            "org.bluez.AgentManager1",
            "UnregisterAgent",
            &(OwnedObjectPath::try_from(AGENT_PATH)?,),
        );
        r
    })();
    update(d, |y| {
        y.set_pair_busy(None);
        y.set_display(None);
    });
    refresh(&mut d.lock());
    if r.is_err() {
        eprintln!(
            "coupler: pairing {address} failed after {}s",
            started.elapsed().as_secs()
        );
    }
    r
}
