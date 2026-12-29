//! The Drives tab: removable media, SD cards, USB sticks, LUKS volumes,
//! honest dirty-page flush progress, and `/proc` open-handle eject diagnostics.

use crate::drawer::{Board, describe};
use crate::wrap_box::WrapBox;
use bar_anchor::widgets::{Tone, label};
use coupler_core::drives::{Volume, VolumeState, format_bytes, format_rate};
use coupler_core::model::Snapshot;
use coupler_core::protocol::Request;
use gtk::prelude::*;
use std::rc::Rc;

fn chip_wrap() -> WrapBox {
    let w = WrapBox::new(4, 4);
    w.add_css_class("k-chip-row");
    w
}

fn badge(text: &str, tone: Option<&str>) -> gtk::Label {
    let l = label(text, &["k-badge"]);
    if let Some(t) = tone {
        l.add_css_class(t);
    }
    l
}

fn action_btn(text: &str, class: Option<&str>, tip: &str) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.add_css_class("drv-btn");
    if let Some(c) = class {
        b.add_css_class(c);
    }
    b.set_focus_on_click(false);
    describe(&b, tip);
    b
}

pub fn build(board: &Rc<Board>, s: &Snapshot) {
    if s.session_locked {
        let banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        banner.add_css_class("drv-lock-banner");
        let icon = label(coupler_core::bar::DRIVE_LOCK, &["drv-glyph", "k-caution"]);
        icon.set_valign(gtk::Align::Center);
        banner.append(&icon);
        let msg = match board.while_locked_policy() {
            coupler_core::config::LockedPolicy::Hold => {
                "Session locked: new drives are held unmounted until unlock."
            }
            coupler_core::config::LockedPolicy::Deny => {
                "Session locked: auto-mount is paused while locked."
            }
            coupler_core::config::LockedPolicy::KnownOnly => {
                "Session locked: unknown drives are held unmounted (configured UUIDs may mount)."
            }
        };
        let txt = label(msg, &["drv-lock-text"]);
        txt.set_wrap(true);
        txt.set_hexpand(true);
        banner.append(&txt);
        board.append_list(&banner);
    }

    if s.volumes.is_empty() {
        let empty = gtk::Box::new(gtk::Orientation::Vertical, 4);
        empty.add_css_class("k-card");
        empty.add_css_class("k-quiet");
        empty.append(&label(
            "No removable drives connected",
            &["drv-empty-title"],
        ));
        let sub = label(
            "Plug in a USB drive, SD card, or encrypted volume. Auto-mounted drives appear under /media/<label> with one-click safe eject.",
            &["drv-empty-sub"],
        );
        sub.set_wrap(true);
        empty.append(&sub);
        board.append_list(&empty);
        return;
    }

    let attention: Vec<&Volume> = s
        .volumes
        .iter()
        .filter(|v| {
            matches!(
                v.state,
                VolumeState::EjectBlocked | VolumeState::Flushing | VolumeState::Error
            )
        })
        .collect();
    if !attention.is_empty() {
        board.section_heading("NEEDS ATTENTION");
        for v in &attention {
            render_volume(board, v);
        }
    }

    let rest: Vec<&Volume> = s
        .volumes
        .iter()
        .filter(|v| {
            !matches!(
                v.state,
                VolumeState::EjectBlocked | VolumeState::Flushing | VolumeState::Error
            )
        })
        .collect();
    if !rest.is_empty() {
        if !attention.is_empty() {
            board.section_heading("VOLUMES");
        } else {
            board.section_heading("REMOVABLE DRIVES");
        }
        for v in rest {
            render_volume(board, v);
        }
    }
}

fn render_volume(board: &Rc<Board>, v: &Volume) {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 7);
    card.add_css_class("k-card");
    card.add_css_class("drv-card");

    let (tone_cls, badge_cls, glyph_tone) = match v.state {
        VolumeState::EjectBlocked => ("k-tint", Some("k-stop"), "k-stop"),
        VolumeState::Error => ("k-tint", Some("k-stop"), "k-stop"),
        VolumeState::Flushing => ("k-tint", Some("k-caution"), "k-caution"),
        VolumeState::Locked | VolumeState::HeldWhileLocked => {
            ("k-tint", Some("k-caution"), "k-caution")
        }
        VolumeState::Mounted => ("k-outline", Some("k-frost"), "k-frost"),
        VolumeState::Unmounted => ("k-quiet", None, ""),
    };
    card.add_css_class(tone_cls);
    match v.state {
        VolumeState::EjectBlocked | VolumeState::Error => card.add_css_class("k-stop"),
        VolumeState::Flushing | VolumeState::Locked | VolumeState::HeldWhileLocked => {
            card.add_css_class("k-caution")
        }
        VolumeState::Mounted => card.add_css_class("k-frost"),
        VolumeState::Unmounted => {}
    }

    let is_busy = board.is_busy(&format!("drv:{}", v.id));

    // ---- header row ----
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let glyph_str = if v.encrypted && !v.unlocked {
        coupler_core::bar::DRIVE_LOCK
    } else if v.connection_bus == "sdio" || v.device.contains("mmcblk") {
        coupler_core::bar::DRIVE_SD
    } else {
        coupler_core::bar::DRIVE
    };
    let glyph = label(glyph_str, &["drv-glyph"]);
    if !glyph_tone.is_empty() {
        glyph.add_css_class(glyph_tone);
    }
    glyph.set_valign(gtk::Align::Center);
    top.append(&glyph);

    let title_col = gtk::Box::new(gtk::Orientation::Vertical, 1);
    title_col.set_hexpand(true);
    let name_lbl = label(&v.label, &["drv-title"]);
    name_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title_col.append(&name_lbl);
    let sub_text = if let Some(mp) = &v.mount_point {
        mp.clone()
    } else if v.size_bytes > 0 {
        format!("{} \u{b7} {}", v.device, format_bytes(v.size_bytes))
    } else {
        v.device.clone()
    };
    let sub_lbl = label(&sub_text, &["drv-meta"]);
    sub_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    title_col.append(&sub_lbl);
    top.append(&title_col);

    let status_badge = badge(v.state.label(), badge_cls);
    status_badge.set_valign(gtk::Align::Center);
    top.append(&status_badge);
    card.append(&top);

    // ---- metadata badge row (wraps cleanly across widths & scales) ----
    let chips = chip_wrap();
    if let Some(fs) = &v.fs_type {
        chips.append(&badge(&fs.to_ascii_uppercase(), None));
    }
    if v.size_bytes > 0 && v.mount_point.is_some() {
        chips.append(&badge(&format_bytes(v.size_bytes), None));
    }
    if v.read_only {
        chips.append(&badge("RO", Some("k-caution")));
    }
    if v.encrypted {
        let enc_label = if v.unlocked {
            "Unlocked".to_string()
        } else {
            v.encryption_label
                .clone()
                .unwrap_or_else(|| "Encrypted".into())
        };
        chips.append(&badge(
            &enc_label,
            Some(if v.unlocked { "k-go" } else { "k-caution" }),
        ));
    }
    if v.broker_secret.is_some() {
        chips.append(&badge("Broker", Some("k-frost")));
    }
    if !v.connection_bus.is_empty() {
        chips.append(&badge(&v.connection_bus.to_ascii_uppercase(), None));
    }
    card.append(&chips);

    // ---- capacity bar when mounted and usage is known ----
    if let (Some(used), true) = (v.used_bytes, v.size_bytes > 0 && v.is_mounted()) {
        let ratio = (used as f64 / v.size_bytes as f64).clamp(0.0, 1.0);
        let bar = gtk::LevelBar::for_interval(0.0, 1.0);
        bar.set_value(ratio);
        bar.add_css_class("meter");
        card.append(&bar);
        let cap = label(
            &format!(
                "{} / {} used ({:.0}%)",
                format_bytes(used),
                format_bytes(v.size_bytes),
                ratio * 100.0
            ),
            &["drv-meta"],
        );
        card.append(&cap);
    }

    // ---- state-specific body ----
    match v.state {
        VolumeState::Flushing => render_flushing(board, &card, v),
        VolumeState::EjectBlocked => render_blockers(board, &card, v, is_busy),
        VolumeState::HeldWhileLocked => {
            let well = gtk::Box::new(gtk::Orientation::Vertical, 4);
            well.add_css_class("drv-well");
            well.add_css_class("k-caution");
            let note = label(
                v.held_reason
                    .as_deref()
                    .unwrap_or("Inserted while the session was locked."),
                &["drv-lock-text"],
            );
            note.set_wrap(true);
            well.append(&note);
            card.append(&well);
        }
        VolumeState::Error => {
            if let Some(err) = &v.error {
                let well = gtk::Box::new(gtk::Orientation::Vertical, 2);
                well.add_css_class("drv-well");
                well.add_css_class("k-stop");
                let lbl = label(err, &["unlock-error"]);
                lbl.set_wrap(true);
                well.append(&lbl);
                card.append(&well);
            }
        }
        _ => {}
    }

    // ---- primary action bar (wraps cleanly) ----
    let actions = chip_wrap();
    match v.state {
        VolumeState::Mounted => {
            if let Some(mp) = v.mount_point.clone() {
                let open_b = action_btn("Open", Some("k-primary"), "Open mount point");
                let b_ref = board.clone();
                open_b.connect_clicked(move |_| b_ref.open_mount_path(&mp));
                actions.append(&open_b);
            }
            let ej_b = action_btn(
                if is_busy {
                    "Ejecting\u{2026}"
                } else {
                    "Safe Eject"
                },
                Some("k-primary"),
                "Flush dirty pages, unmount, lock, and power off (e)",
            );
            ej_b.set_sensitive(!is_busy);
            let b_ref = board.clone();
            let id = v.id.clone();
            ej_b.connect_clicked(move |_| b_ref.drive_eject(&id, false));
            actions.append(&ej_b);
        }
        VolumeState::Flushing => {
            let note = badge("Syncing writes, do not unplug", Some("k-caution"));
            actions.append(&note);
        }
        VolumeState::EjectBlocked => {
            let retry_b = action_btn(
                "Retry Eject",
                Some("k-primary"),
                "Re-check handles and try safe eject again",
            );
            retry_b.set_sensitive(!is_busy);
            let b_ref = board.clone();
            let id = v.id.clone();
            retry_b.connect_clicked(move |_| b_ref.drive_eject(&id, false));
            actions.append(&retry_b);

            let ref_b = action_btn("Refresh", None, "Re-scan /proc open handles");
            let b_ref = board.clone();
            let id = v.id.clone();
            ref_b.connect_clicked(move |_| b_ref.drive_refresh_handles(&id));
            actions.append(&ref_b);

            let armed = board.is_lazy_armed(&v.id);
            let lazy_b = action_btn(
                if armed {
                    "Confirm Lazy?"
                } else {
                    "Lazy Umount"
                },
                Some(if armed { "k-danger" } else { "k-caution" }),
                "Detach filesystem immediately (click twice to confirm)",
            );
            lazy_b.set_sensitive(!is_busy);
            let b_ref = board.clone();
            let id = v.id.clone();
            lazy_b.connect_clicked(move |_| b_ref.drive_lazy_eject_click(&id));
            actions.append(&lazy_b);
        }
        VolumeState::Locked => {
            let unlock_b = action_btn(
                "Unlock",
                Some("k-primary"),
                "Open passphrase prompt to unlock this encrypted volume (u)",
            );
            unlock_b.set_sensitive(!is_busy);
            let b_ref = board.clone();
            let id = v.id.clone();
            unlock_b.connect_clicked(move |_| b_ref.drive_prompt_unlock(&id));
            actions.append(&unlock_b);

            if v.broker_secret.is_some() {
                let br_b = action_btn("Use Broker", None, "Unlock via credential-broker secret");
                br_b.set_sensitive(!is_busy);
                let b_ref = board.clone();
                let id = v.id.clone();
                br_b.connect_clicked(move |_| b_ref.drive_unlock_broker(&id));
                actions.append(&br_b);
            }
        }
        VolumeState::HeldWhileLocked => {
            if v.encrypted && !v.unlocked {
                let u_b = action_btn("Unlock", Some("k-primary"), "Unlock volume");
                u_b.set_sensitive(!is_busy);
                let b_ref = board.clone();
                let id = v.id.clone();
                u_b.connect_clicked(move |_| b_ref.drive_prompt_unlock(&id));
                actions.append(&u_b);
            } else {
                let m_b = action_btn("Mount", Some("k-primary"), "Mount read-write");
                m_b.set_sensitive(!is_busy);
                let b_ref = board.clone();
                let id = v.id.clone();
                m_b.connect_clicked(move |_| b_ref.drive_mount(&id, false));
                actions.append(&m_b);

                let ro_b = action_btn("Mount RO", None, "Mount read-only");
                ro_b.set_sensitive(!is_busy);
                let b_ref = board.clone();
                let id = v.id.clone();
                ro_b.connect_clicked(move |_| b_ref.drive_mount(&id, true));
                actions.append(&ro_b);
            }
            let ig_b = action_btn("Ignore", None, "Dismiss hold warning");
            ig_b.set_sensitive(!is_busy);
            let b_ref = board.clone();
            let id = v.id.clone();
            ig_b.connect_clicked(move |_| b_ref.drive_ignore_held(&id));
            actions.append(&ig_b);
        }
        VolumeState::Unmounted => {
            let m_b = action_btn("Mount", Some("k-primary"), "Mount volume under /media");
            m_b.set_sensitive(!is_busy);
            let b_ref = board.clone();
            let id = v.id.clone();
            m_b.connect_clicked(move |_| b_ref.drive_mount(&id, false));
            actions.append(&m_b);

            let ro_b = action_btn("Mount RO", None, "Mount read-only");
            ro_b.set_sensitive(!is_busy);
            let b_ref = board.clone();
            let id = v.id.clone();
            ro_b.connect_clicked(move |_| b_ref.drive_mount(&id, true));
            actions.append(&ro_b);

            if v.encrypted && v.unlocked {
                let lk_b = action_btn("Lock", None, "Lock cleartext encrypted container");
                lk_b.set_sensitive(!is_busy);
                let b_ref = board.clone();
                let id = v.id.clone();
                lk_b.connect_clicked(move |_| b_ref.drive_lock(&id));
                actions.append(&lk_b);
            }
            if v.can_power_off || v.ejectable {
                let po_b = action_btn("Power Off", None, "Power down / eject drive");
                po_b.set_sensitive(!is_busy);
                let b_ref = board.clone();
                let id = v.id.clone();
                po_b.connect_clicked(move |_| b_ref.drive_eject(&id, false));
                actions.append(&po_b);
            }
        }
        VolumeState::Error => {
            if v.is_mounted() {
                let ej_b = action_btn("Retry Eject", Some("k-primary"), "Retry safe eject");
                ej_b.set_sensitive(!is_busy);
                let b_ref = board.clone();
                let id = v.id.clone();
                ej_b.connect_clicked(move |_| b_ref.drive_eject(&id, false));
                actions.append(&ej_b);
            } else {
                if v.encrypted && !v.unlocked {
                    let u_b = action_btn("Unlock", Some("k-primary"), "Try unlocking again");
                    u_b.set_sensitive(!is_busy);
                    let b_ref = board.clone();
                    let id = v.id.clone();
                    u_b.connect_clicked(move |_| b_ref.drive_prompt_unlock(&id));
                    actions.append(&u_b);
                } else {
                    let m_b = action_btn("Mount", Some("k-primary"), "Try mounting again");
                    m_b.set_sensitive(!is_busy);
                    let b_ref = board.clone();
                    let id = v.id.clone();
                    m_b.connect_clicked(move |_| b_ref.drive_mount(&id, false));
                    actions.append(&m_b);
                }
                if v.can_power_off || v.ejectable {
                    let po_b = action_btn(
                        "Retry Power Off",
                        None,
                        "Retry powering off or ejecting this drive",
                    );
                    po_b.set_sensitive(!is_busy);
                    let b_ref = board.clone();
                    let id = v.id.clone();
                    po_b.connect_clicked(move |_| b_ref.drive_eject(&id, false));
                    actions.append(&po_b);
                }
            }
        }
    }
    card.append(&actions);

    board.push_tile_widget(format!("drv:{}", v.id), &card);
}

pub(crate) fn flush_detail(v: &Volume) -> String {
    if let Some(fp) = &v.flush {
        let mut parts = vec![format!("Flushed {}", format_bytes(fp.bytes_flushed))];
        if fp.rate_bps > 0.0 {
            parts.push(format_rate(fp.rate_bps));
        }
        if fp.inflight_ios > 0 {
            parts.push(format!("{}\u{00a0}in-flight", fp.inflight_ios));
        }
        parts.join(" \u{b7} ")
    } else {
        "Flushing writes via syncfs\u{2026}".into()
    }
}

fn render_flushing(board: &Rc<Board>, card: &gtk::Box, v: &Volume) {
    let well = gtk::Box::new(gtk::Orientation::Vertical, 4);
    well.add_css_class("drv-well");
    well.add_css_class("k-caution");

    let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let dot = label("\u{25cf}", &["drv-flush-dot", "k-caution"]);
    dot.set_valign(gtk::Align::Center);
    head.append(&dot);
    let status = label("Syncing kernel write cache", &["drv-flush-live"]);
    status.set_hexpand(true);
    head.append(&status);
    well.append(&head);

    let lbl = label(&flush_detail(v), &["drv-meta"]);
    lbl.set_wrap(true);
    well.append(&lbl);
    board.register_flush_label(v.id.clone(), lbl);
    card.append(&well);
}

fn render_blockers(board: &Rc<Board>, card: &gtk::Box, v: &Volume, is_busy: bool) {
    let well = gtk::Box::new(gtk::Orientation::Vertical, 5);
    well.add_css_class("drv-well");
    well.add_css_class("k-stop");

    let head = label(
        &format!(
            "Held open by {} process{}",
            v.blockers.len(),
            if v.blockers.len() == 1 { "" } else { "es" }
        ),
        &["k-label", "k-stop"],
    );
    well.append(&head);

    for h in &v.blockers {
        let row = gtk::Box::new(gtk::Orientation::Vertical, 3);
        row.add_css_class("drv-handle-row");

        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let app_title = if h.window_id.is_some()
            && !h.comm.is_empty()
            && !h.comm.eq_ignore_ascii_case(&h.app)
        {
            format!("{} in {} (PID {})", h.comm, h.app, h.pid)
        } else {
            format!("{} (PID {})", h.app, h.pid)
        };
        let app_lbl = label(&app_title, &["drv-handle-app", "k-num"]);
        app_lbl.set_hexpand(true);
        app_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        top.append(&app_lbl);

        if let Some(ws) = &h.workspace {
            top.append(&badge(ws, None));
        }
        top.append(&badge(
            h.kind.short_label(),
            if h.kind.is_write() {
                Some("k-stop")
            } else {
                None
            },
        ));
        row.append(&top);

        let path_lbl = label(&h.path, &["drv-handle-path"]);
        path_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        row.append(&path_lbl);

        let btns = chip_wrap();
        if let Some(wid) = h.window_id.clone() {
            let foc_b = action_btn("Focus", None, "Focus the window holding this mount");
            let b_ref = board.clone();
            foc_b.connect_clicked(move |_| {
                let target = bar_anchor::wm::WindowTarget::Id(wid.clone());
                let _ = bar_anchor::wm::focus(&target);
                b_ref.hide_drawer();
            });
            btns.append(&foc_b);
        }

        let copy_b = action_btn("Copy path", None, "Copy open file path to clipboard");
        let path_copy = h.path.clone();
        let b_ref = board.clone();
        copy_b.connect_clicked(move |btn| {
            btn.display().clipboard().set_text(&path_copy);
            b_ref.flash_notice("Path copied to clipboard", Tone::Info);
        });
        btns.append(&copy_b);

        let close_b = action_btn(
            if h.window_id.is_some() {
                "Close window"
            } else {
                "Stop PID"
            },
            Some("k-danger"),
            if h.window_id.is_some() {
                "Close the window holding this mount (may close other tabs in it)"
            } else {
                "Send SIGTERM to this process"
            },
        );
        close_b.set_sensitive(!is_busy);
        let b_ref = board.clone();
        let id = v.id.clone();
        let pid = h.pid;
        close_b.connect_clicked(move |_| {
            b_ref.send_drive(
                Request::DriveCloseBlocker {
                    id: id.clone(),
                    pid,
                    force: false,
                },
                format!("drv:{id}"),
            );
        });
        btns.append(&close_b);

        row.append(&btns);
        well.append(&row);
    }

    card.append(&well);
}
