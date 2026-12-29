//! The system bus: BlueZ and UPower. zbus is async; every call here drives
//! to completion on the calling thread (`zbus::block_on`), and all signal
//! streams are polled together on one loop ([`next_signal`]). Values become
//! `coupler_core::sources::Value`s here, so everything after this file is
//! testable without a bus.

use anyhow::Result;
use coupler_core::sources::{Props, Value};
use futures_core::Stream;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;
use zbus::{
    Connection, DynamicType, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant,
    Variant,
};

pub const BLUEZ: &str = "org.bluez";
pub const DEVICE1: &str = "org.bluez.Device1";
pub const BATTERY1: &str = "org.bluez.Battery1";
pub const ADAPTER1: &str = "org.bluez.Adapter1";
pub const UPOWER: &str = "org.freedesktop.UPower";
pub const UPOWER_PATH: &str = "/org/freedesktop/UPower";
pub const UPOWER_DEVICE: &str = "org.freedesktop.UPower.Device";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";

/// A system-bus connection whose method calls give up after `timeout`.
pub fn system(timeout: Duration) -> Result<Connection> {
    Ok(zbus::block_on(
        zbus::connection::Builder::system()
            .method_timeout(timeout)
            .build(),
    )?)
}

fn call<B>(
    conn: &Connection,
    bus: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<Message>
where
    B: serde::ser::Serialize + DynamicType,
{
    zbus::block_on(conn.call_method(Some(bus), path, Some(iface), method, body))
}

/// Subscribes to every rule on `conn` before reading initial state.
pub fn subscribe_all(
    conn: &Connection,
    rules: Vec<MatchRule<'static>>,
) -> Result<Vec<MessageStream>> {
    zbus::block_on(async {
        let mut streams = Vec::with_capacity(rules.len());
        for rule in rules {
            streams.push(MessageStream::for_match_rule(rule, conn, NonZeroUsize::new(256)).await?);
        }
        Ok(streams)
    })
}

/// Waits for the next signal from any stream in `streams`, polling them
/// round-robin on one async loop. Returns `None` once all streams have ended.
pub fn next_signal(streams: &mut Vec<MessageStream>, start: &mut usize) -> Option<Message> {
    if streams.is_empty() {
        return None;
    }
    zbus::block_on(std::future::poll_fn(|cx| {
        let mut i = 0;
        while i < streams.len() {
            let idx = (*start + i) % streams.len();
            match Pin::new(&mut streams[idx]).poll_next(cx) {
                Poll::Ready(Some(Ok(msg))) => {
                    *start = (idx + 1) % streams.len();
                    return Poll::Ready(Some(msg));
                }
                // Re-poll after an error so this stream registers its waker.
                Poll::Ready(Some(Err(_))) => continue,
                Poll::Ready(None) => {
                    drop(streams.swap_remove(idx));
                    if streams.is_empty() {
                        return Poll::Ready(None);
                    }
                    *start %= streams.len();
                    i = 0;
                }
                Poll::Pending => i += 1,
            }
        }
        Poll::Pending
    }))
}

/// The rules the watcher follows: properties under BlueZ's and UPower's
/// trees, BlueZ's object manager, UPower's device list, and both names
/// coming and going.
pub fn rules() -> Result<Vec<MatchRule<'static>>> {
    use zbus::message::Type;
    let sig = || MatchRule::builder().msg_type(Type::Signal);
    Ok(vec![
        sig()
            .sender(BLUEZ)
            .interface(PROPERTIES)
            .member("PropertiesChanged")
            .path_namespace("/org/bluez")
            .build()?,
        sig()
            .sender(UPOWER)
            .interface(PROPERTIES)
            .member("PropertiesChanged")
            .path_namespace("/org/freedesktop/UPower/devices")
            .build()?,
        sig()
            .sender(BLUEZ)
            .interface(OBJECT_MANAGER)
            .path("/")
            .build()?,
        sig()
            .sender(UPOWER)
            .interface(UPOWER)
            .path(UPOWER_PATH)
            .build()?,
        sig()
            .sender("org.freedesktop.DBus")
            .interface("org.freedesktop.DBus")
            .member("NameOwnerChanged")
            .add_arg(BLUEZ)
            .build()?,
        sig()
            .sender("org.freedesktop.DBus")
            .interface("org.freedesktop.DBus")
            .member("NameOwnerChanged")
            .add_arg(UPOWER)
            .build()?,
    ])
}

/// A D-Bus value as a [`Value`].
pub fn value(v: &Variant) -> Value {
    match v {
        Variant::Bool(b) => Value::Bool(*b),
        Variant::U8(x) => Value::UInt(*x as u64),
        Variant::U16(x) => Value::UInt(*x as u64),
        Variant::U32(x) => Value::UInt(*x as u64),
        Variant::U64(x) => Value::UInt(*x),
        Variant::I16(x) => Value::Int(*x as i64),
        Variant::I32(x) => Value::Int(*x as i64),
        Variant::I64(x) => Value::Int(*x),
        Variant::F64(x) => Value::Float(*x),
        Variant::Str(s) => Value::Str(s.to_string()),
        Variant::ObjectPath(p) => Value::Str(p.to_string()),
        Variant::Variant(inner) => value(inner),
        Variant::Array(a) => {
            let list: Vec<String> = a
                .iter()
                .filter_map(|item| match item {
                    Variant::Str(s) => Some(s.to_string()),
                    _ => None,
                })
                .collect();
            if list.is_empty() {
                Value::Other
            } else {
                Value::StrList(list)
            }
        }
        Variant::Dict(d) => {
            let keys: Vec<u16> = d
                .iter()
                .filter_map(|(k, _)| match k {
                    Variant::U16(id) => Some(*id),
                    _ => None,
                })
                .collect();
            if keys.is_empty() {
                Value::Other
            } else {
                Value::U16Keys(keys)
            }
        }
        _ => Value::Other,
    }
}

pub fn props(map: &HashMap<String, OwnedVariant>) -> Props {
    map.iter().map(|(k, v)| (k.clone(), value(v))).collect()
}

/// Each object's interfaces and their properties.
pub type Objects = HashMap<String, HashMap<String, Props>>;

fn objects(
    raw: HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>>,
) -> Objects {
    raw.into_iter()
        .map(|(p, ifaces)| {
            (
                p.to_string(),
                ifaces.into_iter().map(|(i, m)| (i, props(&m))).collect(),
            )
        })
        .collect()
}

/// Everything BlueZ has.
pub fn managed_objects(conn: &Connection) -> Result<Objects> {
    let reply = call(conn, BLUEZ, "/", OBJECT_MANAGER, "GetManagedObjects", &())?;
    let raw: HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>> =
        reply.body().deserialize()?;
    Ok(objects(raw))
}

/// The unique name that owns `name` now, or `None`.
pub fn owner(conn: &Connection, name: &str) -> Option<String> {
    call(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetNameOwner",
        &(name,),
    )
    .ok()
    .and_then(|r| r.body().deserialize::<String>().ok())
}

pub fn get_all(conn: &Connection, bus: &str, path: &str, iface: &str) -> Result<Props> {
    let reply = call(conn, bus, path, PROPERTIES, "GetAll", &(iface,))?;
    let map: HashMap<String, OwnedVariant> = reply.body().deserialize()?;
    Ok(props(&map))
}

/// UPower's devices: each one's path and properties.
pub fn upower_devices(conn: &Connection) -> Result<Vec<(String, Props)>> {
    let reply = call(conn, UPOWER, UPOWER_PATH, UPOWER, "EnumerateDevices", &())?;
    let paths: Vec<OwnedObjectPath> = reply.body().deserialize()?;
    let mut out = vec![];
    for p in paths {
        let p = p.to_string();
        if let Ok(props) = get_all(conn, UPOWER, &p, UPOWER_DEVICE) {
            out.push((p, props));
        }
    }
    Ok(out)
}

/// `Connect` or `Disconnect` on a Bluetooth device. Connecting waits for
/// the device, up to the connection's method timeout.
pub fn device_call(conn: &Connection, path: &str, method: &str) -> Result<()> {
    call(conn, BLUEZ, path, DEVICE1, method, &())?;
    Ok(())
}

/// Sets a property on a BlueZ object.
pub fn set_property(
    conn: &Connection,
    path: &str,
    iface: &str,
    name: &str,
    val: Variant<'_>,
) -> Result<()> {
    call(conn, BLUEZ, path, PROPERTIES, "Set", &(iface, name, val))?;
    Ok(())
}

/// A PropertiesChanged signal: its interface, changed properties, and
/// invalidated property names.
pub fn properties_changed(m: &Message) -> Option<(String, Props, Vec<String>)> {
    let (iface, changed, invalidated): (String, HashMap<String, OwnedVariant>, Vec<String>) =
        m.body().deserialize().ok()?;
    Some((iface, props(&changed), invalidated))
}

/// InterfacesAdded: the object and its new interfaces.
pub fn interfaces_added(m: &Message) -> Option<(String, HashMap<String, Props>)> {
    let (path, ifaces): (
        OwnedObjectPath,
        HashMap<String, HashMap<String, OwnedVariant>>,
    ) = m.body().deserialize().ok()?;
    Some((
        path.to_string(),
        ifaces.into_iter().map(|(i, m)| (i, props(&m))).collect(),
    ))
}

/// InterfacesRemoved: the object and the interfaces it lost.
pub fn interfaces_removed(m: &Message) -> Option<(String, Vec<String>)> {
    let (path, ifaces): (OwnedObjectPath, Vec<String>) = m.body().deserialize().ok()?;
    Some((path.to_string(), ifaces))
}

/// A signal whose body is one object path (UPower's DeviceAdded).
pub fn object_path(m: &Message) -> Option<String> {
    m.body()
        .deserialize::<OwnedObjectPath>()
        .ok()
        .map(|p| p.to_string())
}

/// NameOwnerChanged: the name, its old owner and its new one.
pub fn name_owner_changed(m: &Message) -> Option<(String, String, String)> {
    m.body().deserialize().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_filter_name_owner_changed_and_senders() {
        let rules = rules().unwrap();
        let noc: Vec<_> = rules
            .iter()
            .filter(|r| r.member().is_some_and(|m| m.as_str() == "NameOwnerChanged"))
            .collect();
        assert_eq!(noc.len(), 2);
        let mut args: Vec<_> = noc
            .iter()
            .map(|r| {
                assert_eq!(r.sender().map(|s| s.as_str()), Some("org.freedesktop.DBus"));
                r.args().first().map(|(_, a)| a.as_str()).unwrap()
            })
            .collect();
        args.sort();
        assert_eq!(args, vec![BLUEZ, UPOWER]);
        assert!(rules.iter().all(|r| r.sender().is_some()));
    }
}
