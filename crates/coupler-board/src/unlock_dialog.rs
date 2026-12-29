//! Centered Layer-Shell encrypted-volume unlock dialog, modeled on
//! `depot-polkit`'s password dialog: styled with `bar-anchor`'s drawer look,
//! scale classes, and suite monospace font, with `PasswordEntry` undo disabled
//! and raw-buffer overwrite when taking the passphrase.

use crate::drawer::Board;
use bar_anchor::widgets::label;
use coupler_core::drives::{SecretString, UnlockPrompt, zeroize_string};
use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{KeyboardMode, Layer, LayerShell};
use std::cell::Cell;
use std::ffi::CStr;
use std::rc::Rc;

const NAMESPACE: &str = "coupler-unlock";

pub struct UnlockDialog {
    pub window: gtk::ApplicationWindow,
    pub panel: gtk::Box,
    pub volume_id: String,
    entry: gtk::PasswordEntry,
    error_lbl: gtk::Label,
    broker_btn: Option<gtk::Button>,
    unlock_btn: gtk::Button,
    busy: Cell<bool>,
}

/// Reads the entry's raw NUL-terminated buffer directly into a `SecretString`,
/// then overwrites the widget buffer with placeholder bytes before clearing it.
fn take_passphrase(entry: &gtk::Editable) -> SecretString {
    let text = unsafe {
        let ptr = gtk::ffi::gtk_editable_get_text(entry.to_glib_none().0);
        if ptr.is_null() {
            return SecretString::new(String::new());
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    };
    if !text.is_empty() {
        let mut mask = "x".repeat(text.len());
        entry.set_text(&mask);
        entry.set_text("");
        zeroize_string(&mut mask);
    }
    SecretString::new(text)
}

impl UnlockDialog {
    pub fn new(
        app: &gtk::Application,
        board: &Rc<Board>,
        prompt: &UnlockPrompt,
        layer: bool,
    ) -> Rc<Self> {
        let window = gtk::ApplicationWindow::new(app);
        window.set_title(Some("Unlock Volume"));
        window.add_css_class("drawer");
        window.add_css_class("unlock-dialog");
        window.add_css_class("coupler");
        let suite_cfg = bar_anchor::config::Config::load();
        let factor = suite_cfg.scale.factor();
        if factor >= 1.10 {
            window.add_css_class("scale-comfort");
        }
        if factor >= 1.22 {
            window.add_css_class("scale-large");
        }
        window.set_decorated(false);
        window.set_resizable(false);
        if layer && bar_anchor::drawer::layer_shell_available() {
            window.init_layer_shell();
            window.set_namespace(Some(NAMESPACE));
            window.set_layer(Layer::Overlay);
            window.set_keyboard_mode(KeyboardMode::Exclusive);
        }

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
        panel.add_css_class("unlock-panel");
        let width = (380.0 * factor.clamp(1.0, 1.35)).round() as i32;
        panel.set_size_request(width, -1);

        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let lock_icon = label(coupler_core::bar::DRIVE_LOCK, &["drv-glyph", "k-caution"]);
        lock_icon.set_valign(gtk::Align::Center);
        head.append(&lock_icon);
        let title_box = gtk::Box::new(gtk::Orientation::Vertical, 1);
        title_box.append(&label(
            &format!("Unlock {}", prompt.label),
            &["unlock-title"],
        ));
        let mut meta = prompt.device.clone();
        if let Some(enc) = &prompt.encryption_label {
            meta.push_str(&format!(" \u{b7} {enc}"));
        }
        if let Some(uuid) = &prompt.uuid {
            let short: String = uuid.chars().take(13).collect();
            meta.push_str(&format!(" \u{b7} UUID {short}"));
        }
        title_box.append(&label(&meta, &["unlock-sub"]));
        head.append(&title_box);
        panel.append(&head);

        let entry = gtk::PasswordEntry::new();
        entry.add_css_class("unlock-entry");
        entry.set_show_peek_icon(true);
        entry.set_enable_undo(false);
        entry.set_placeholder_text(Some("Passphrase"));
        entry.set_sensitive(!prompt.busy);
        panel.append(&entry);

        let error_lbl = label(prompt.error.as_deref().unwrap_or(""), &["unlock-error"]);
        error_lbl.set_wrap(true);
        error_lbl.set_visible(prompt.error.is_some());
        panel.append(&error_lbl);

        let btns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        btns.set_halign(gtk::Align::End);

        let cancel_btn = gtk::Button::with_label("Cancel");
        cancel_btn.add_css_class("drv-btn");
        let b_ref = board.clone();
        cancel_btn.connect_clicked(move |_| b_ref.cancel_unlock_prompt());
        btns.append(&cancel_btn);

        let broker_btn = if prompt.broker_secret.is_some() {
            let br_btn = gtk::Button::with_label("Use Broker");
            br_btn.add_css_class("drv-btn");
            br_btn.set_sensitive(!prompt.busy);
            let b_ref = board.clone();
            let id = prompt.volume_id.clone();
            br_btn.connect_clicked(move |_| b_ref.drive_unlock_broker(&id));
            btns.append(&br_btn);
            Some(br_btn)
        } else {
            None
        };

        let unlock_btn = gtk::Button::with_label(if prompt.busy {
            "Unlocking\u{2026}"
        } else {
            "Unlock"
        });
        unlock_btn.add_css_class("drv-btn");
        unlock_btn.add_css_class("k-primary");
        unlock_btn.set_sensitive(!prompt.busy);
        btns.append(&unlock_btn);
        panel.append(&btns);

        window.set_child(Some(&panel));

        let dlg = Rc::new(UnlockDialog {
            window,
            panel,
            volume_id: prompt.volume_id.clone(),
            entry,
            error_lbl,
            broker_btn,
            unlock_btn,
            busy: Cell::new(prompt.busy),
        });

        let submit = {
            let d = Rc::downgrade(&dlg);
            let b = board.clone();
            move || {
                let Some(d) = d.upgrade() else {
                    return;
                };
                if d.busy.get() {
                    return;
                }
                let pw = take_passphrase(d.entry.upcast_ref::<gtk::Editable>());
                if pw.is_empty() {
                    return;
                }
                b.drive_unlock_passphrase(&d.volume_id, pw);
            }
        };
        let s1 = submit.clone();
        dlg.unlock_btn.connect_clicked(move |_| s1());
        let s2 = submit;
        dlg.entry.connect_activate(move |_| s2());

        let key_ctrl = gtk::EventControllerKey::new();
        let b_esc = board.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                b_esc.cancel_unlock_prompt();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        dlg.window.add_controller(key_ctrl);

        dlg.window.present();
        dlg.entry.grab_focus();
        dlg
    }

    pub fn update(&self, prompt: &UnlockPrompt) {
        let was_busy = self.busy.replace(prompt.busy);
        self.error_lbl
            .set_text(prompt.error.as_deref().unwrap_or(""));
        self.error_lbl.set_visible(prompt.error.is_some());
        self.entry.set_sensitive(!prompt.busy);
        if let Some(ref br) = self.broker_btn {
            br.set_sensitive(!prompt.busy);
        }
        self.unlock_btn.set_label(if prompt.busy {
            "Unlocking\u{2026}"
        } else {
            "Unlock"
        });
        self.unlock_btn.set_sensitive(!prompt.busy);
        if was_busy && !prompt.busy {
            self.entry.grab_focus();
        }
    }

    pub fn close(&self) {
        let _ = take_passphrase(self.entry.upcast_ref::<gtk::Editable>());
        self.window.close();
    }
}
