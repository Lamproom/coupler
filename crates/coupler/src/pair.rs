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
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use zbus::{Connection, ObjectPath, OwnedObjectPath, Variant};

const AGENT_PATH: &str = "/io/github/nathanielinman/coupler/agent";
/// Discovery stops on its own after this, even if the drawer never says.
const DISCOVER_FOR: Duration = Duration::from_secs(120);
/// How long a passkey waits for an answer.
const CONFIRM_WAIT: Duration = Duration::from_secs(30);

struct AnswerState {
    /// `None` while waiting, `Some(Some(accept))` for an answer, `Some(None)` on timeout.
    result: Option<Option<bool>>,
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

    fn resolve(&self, result: Option<bool>) -> bool {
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
    type Output = Option<bool>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<bool>> {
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
            refresh(&mut st);
        }
    }
}

/// The discovery that runs (generation counter and stop sender).
static DISCOVERY: Mutex<(u64, Option<mpsc::Sender<()>>)> = Mutex::new((0, None));
/// Where the drawer's answer to a passkey goes.
static ANSWER: OnceLock<Mutex<Option<Arc<AnswerChannel>>>> = OnceLock::new();

fn answer_slot() -> &'static Mutex<Option<Arc<AnswerChannel>>> {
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

fn clear_discovery_if_current(d: &Shared, seq: u64) {
    let cleared = {
        let mut slot = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
        // A newer discovery took over: it owns the flag now.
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
    // Keep DISCOVERY unlocked across all D-Bus I/O.
    let started = match start() {
        Ok(v) => v,
        Err(e) => {
            clear_discovery_if_current(d, seq);
            return Err(e);
        }
    };
    let (tx, rx) = mpsc::channel::<()>();
    {
        let mut slot = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
        if slot.0 != seq {
            drop(slot);
            stop(started);
            return Ok(());
        }
        slot.1 = Some(tx);
        d.lock().yard.set_discovering(true);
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

/// Turns discovery on (for at most two minutes) or off.
pub fn discover(d: &Shared, on: bool) -> Result<()> {
    discover_with(
        d,
        on,
        || {
            let conn = dbus::system(Duration::from_secs(5))?;
            let cached = d.lock().yard.adapter().map(String::from);
            let path = match cached {
                Some(p) => p,
                None => {
                    let p = adapter(&conn)?;
                    d.lock().yard.set_adapter(Some(p.clone()));
                    p
                }
            };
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

/// The drawer's answer to a passkey.
pub fn confirm(accept: bool) -> Result<()> {
    let ch = answer_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match ch {
        Some(ch) if ch.resolve(Some(accept)) => Ok(()),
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

    /// The one question: does the device show this passkey? Awaits the drawer
    /// without blocking the D-Bus runtime so `Cancel` can still run.
    async fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> Result<(), AgentError> {
        let (address, name) = self.who(&device);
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
            prev.resolve(None);
        }
        update(&self.d, |y| {
            y.set_confirm(Some(Confirm {
                address,
                name,
                passkey: format!("{passkey:06}"),
            }))
        });
        refresh(&mut self.d.lock());
        let timer = ch.clone();
        std::thread::spawn(move || {
            let st = timer.state.lock().unwrap_or_else(|e| e.into_inner());
            let (st, res) = timer
                .cv
                .wait_timeout_while(st, CONFIRM_WAIT, |s| !s.done && s.result.is_none())
                .unwrap_or_else(|e| e.into_inner());
            let timed_out = res.timed_out() && !st.done && st.result.is_none();
            drop(st);
            if timed_out {
                timer.resolve(None);
            }
        });
        let answer = WaitAnswer(ch).await;
        drop(guard);
        match answer {
            Some(true) => Ok(()),
            Some(false) => Err(AgentError::Rejected("rejected in the drawer".into())),
            None => Err(AgentError::Canceled("nobody answered".into())),
        }
    }

    /// Pairing was asked for from the drawer, so it is authorized.
    async fn request_authorization(&self, _device: ObjectPath<'_>) {}

    async fn authorize_service(&self, _device: ObjectPath<'_>, _uuid: String) {}

    async fn cancel(&self) {
        let ch = answer_slot()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(ch) = ch {
            ch.resolve(Some(false));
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
            zbus::connection::Builder::system()
                .serve_at(AGENT_PATH, Agent { d: d.clone() })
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
                    &(dbus::DEVICE1, "Trusted", Variant::from(true)),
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
        let ch = answer_slot()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(ch) = ch {
            ch.resolve(None);
        }
        r
    })();
    update(d, |y| {
        y.set_pair_busy(None);
        y.set_display(None);
        y.set_confirm(None);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_channel_resolves_without_blocking() {
        let ch = AnswerChannel::new();
        let ch_tx = ch.clone();
        let t = std::thread::spawn(move || {
            assert!(ch_tx.resolve(Some(true)));
            assert!(!ch_tx.resolve(Some(false)));
        });
        let got = zbus::block_on(WaitAnswer(ch));
        t.join().unwrap();
        assert_eq!(got, Some(true));

        let ch = AnswerChannel::new();
        assert!(ch.resolve(Some(false)));
        assert_eq!(zbus::block_on(WaitAnswer(ch)), Some(false));
    }

    #[test]
    fn answer_guard_clears_confirm_only_for_active_slot() {
        let d = crate::daemon::test_shared();
        let confirm = || Confirm {
            address: "AA:BB:CC:DD:EE:FF".into(),
            name: "Pad".into(),
            passkey: "123456".into(),
        };

        // Dropping an outdated guard must leave the newer slot and confirm alone.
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

        // Dropping the active guard clears both the slot and confirm state.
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
        // Calling discover(false) with no active sender still clears discovering.
        d.lock().yard.set_discovering(true);
        discover_with(&d, false, || Ok(()), |_| {}).unwrap();
        assert!(!d.lock().yard.discovering());

        // An error after stopping an active discovery clears discovering.
        {
            let mut slot = DISCOVERY.lock().unwrap_or_else(|e| e.into_inner());
            slot.1 = Some(stop_tx);
        }
        d.lock().yard.set_discovering(true);
        let err = discover_with(&d, true, || Err::<(), _>(anyhow!("boom")), |_| {}).unwrap_err();
        assert!(err.to_string().contains("boom"));
        assert!(stop_rx.try_recv().is_ok());
        assert!(!d.lock().yard.discovering());
    }
}
