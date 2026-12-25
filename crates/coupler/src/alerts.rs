//! Low-battery notifications through `org.freedesktop.Notifications` on
//! the session bus (Telegraph on this desk). When to send one is
//! `coupler_core::alert`'s; this only delivers it.

use anyhow::Result;
use std::collections::HashMap;
use std::time::Duration;
use zbus::Connection;
use zbus::zvariant::Value;

#[derive(Default)]
pub struct Notifier {
    conn: Option<Connection>,
}

impl Notifier {
    pub fn new() -> Notifier {
        Notifier::default()
    }

    fn conn(&mut self) -> Result<&Connection> {
        if self.conn.is_none() {
            self.conn = Some(zbus::block_on(
                zbus::connection::Builder::session()?
                    .method_timeout(Duration::from_secs(5))
                    .build(),
            )?);
        }
        Ok(self.conn.as_ref().expect("connected above"))
    }

    /// Sends one notification. A bus or server that is gone is reported,
    /// and the next one connects again.
    pub fn send(&mut self, summary: &str, body: &str, urgency: u8) -> Result<()> {
        let r = (|| -> Result<()> {
            let conn = self.conn()?;
            let mut hints: HashMap<&str, Value> = HashMap::new();
            hints.insert("urgency", Value::U8(urgency));
            hints.insert("category", Value::from("device"));
            hints.insert("desktop-entry", Value::from("coupler"));
            let icon = if urgency >= 2 {
                "battery-empty"
            } else {
                "battery-caution"
            };
            zbus::block_on(conn.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    "Coupler",
                    0u32,
                    icon,
                    summary,
                    body,
                    Vec::<&str>::new(),
                    hints,
                    -1i32,
                ),
            ))?;
            Ok(())
        })();
        if r.is_err() {
            self.conn = None;
        }
        r
    }
}
