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
        let _ = self.send_actions(summary, body, urgency, icon, &[], 0)?;
        Ok(())
    }

    /// Sends a notification with optional freedesktop action buttons
    /// (`[key1, label1, key2, label2, ...]`), returning the notification id.
    pub fn send_actions(
        &mut self,
        summary: &str,
        body: &str,
        urgency: u8,
        icon: &str,
        actions: &[(&str, &str)],
        replaces_id: u32,
    ) -> Result<u32> {
        let r = (|| -> Result<u32> {
            let conn = self.conn()?;
            let mut hints: HashMap<&str, Variant> = HashMap::new();
            hints.insert("urgency", Variant::U8(urgency));
            hints.insert("category", Variant::from("device"));
            hints.insert("desktop-entry", Variant::from("coupler"));
            let mut flat: Vec<&str> = Vec::with_capacity(actions.len() * 2);
            for (k, label) in actions {
                flat.push(k);
                flat.push(label);
            }
            let reply = zbus::block_on(conn.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    "Coupler",
                    replaces_id,
                    icon,
                    summary,
                    body,
                    flat,
                    hints,
                    -1i32,
                ),
            ))?;
            Ok(reply.body().deserialize::<u32>().unwrap_or(0))
        })();
        if r.is_err() {
            self.conn = None;
        }
        r
    }
}

/// Spawns a listener on the session bus for `ActionInvoked` signals from
/// Telegraph (`org.freedesktop.Notifications`), forwarding `(notif_id, action_key)`.
pub fn spawn_action_listener(on_action: impl Fn(u32, String) + Send + 'static) {
    use futures_core::Stream;
    use std::num::NonZeroUsize;
    use std::pin::Pin;
    use zbus::{MatchRule, MessageStream};

    std::thread::spawn(move || {
        loop {
            let res = zbus::block_on(async {
                let conn = zbus::connection::Builder::session().build().await?;
                let rule = MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .sender("org.freedesktop.Notifications")
                    .interface("org.freedesktop.Notifications")
                    .member("ActionInvoked")
                    .path("/org/freedesktop/Notifications")
                    .build()?;
                let mut stream =
                    MessageStream::for_match_rule(rule, &conn, NonZeroUsize::new(64)).await?;
                loop {
                    let next = std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await;
                    match next {
                        Some(Ok(msg)) => {
                            if let Ok((id, key)) = msg.body().deserialize::<(u32, String)>() {
                                on_action(id, key);
                            }
                        }
                        Some(Err(_)) => continue,
                        None => break,
                    }
                }
                Ok::<(), anyhow::Error>(())
            });
            if res.is_err() {
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    });
}
