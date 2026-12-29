//! Low-battery notifications through `org.freedesktop.Notifications` on
//! the session bus (Telegraph on this desk). When to send one is
//! `coupler_core::alert`'s; this only delivers it.

use anyhow::Result;
use std::collections::HashMap;
use std::time::Duration;
use zbus::{Connection, Variant};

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
                zbus::connection::Builder::session()
                    .method_timeout(Duration::from_secs(5))
                    .build(),
            )?);
        }
        Ok(self.conn.as_ref().expect("connected above"))
    }

    /// Sends one notification using the default battery icon.
    pub fn send(&mut self, summary: &str, body: &str, urgency: u8) -> Result<()> {
        let icon = if urgency >= 2 {
            "battery-empty"
        } else {
            "battery-caution"
        };
        self.send_with_icon(summary, body, urgency, icon)
    }

    /// Sends one notification with a specific freedesktop icon name.
    pub fn send_with_icon(
        &mut self,
        summary: &str,
        body: &str,
        urgency: u8,
        icon: &str,
    ) -> Result<()> {
        let r = (|| -> Result<()> {
            let conn = self.conn()?;
            let mut hints: HashMap<&str, Variant> = HashMap::new();
            hints.insert("urgency", Variant::U8(urgency));
            hints.insert("category", Variant::from("device"));
            hints.insert("desktop-entry", Variant::from("coupler"));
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
