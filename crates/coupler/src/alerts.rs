//! Low-battery notifications through `org.freedesktop.Notifications` on
//! the session bus (Telegraph on this desk). When to send one is
//! `coupler_core::alert`'s; this only delivers it.

use anyhow::{Result, anyhow};
use bar_anchor::notify::{self, Notification, Urgency};

#[derive(Default)]
pub struct Notifier;

impl Notifier {
    pub fn new() -> Notifier {
        Notifier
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
        let urg = match urgency {
            0 => Urgency::Low,
            2.. => Urgency::Critical,
            _ => Urgency::Normal,
        };
        let mut notif = Notification::new("Coupler", summary, body)
            .replaces(replaces_id)
            .icon(icon)
            .urgency(urg)
            .category("device")
            .desktop_entry("coupler")
            .raw_body();
        for &(k, label) in actions {
            notif = notif.action(k, label);
        }
        notify::send(&notif)
            .map(|sent| sent.id)
            .map_err(|e| anyhow!("{e}"))
    }
}

/// Spawns a listener on the session bus for `ActionInvoked` signals from
/// Telegraph (`org.freedesktop.Notifications`), forwarding `(notif_id, action_key)`.
pub fn spawn_action_listener(on_action: impl Fn(u32, String) + Send + 'static) {
    let _ = notify::watch_actions(None, move |_sender, id, key| on_action(id, key));
}
