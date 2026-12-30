//! Startup: the application, the daemon subscription, and a watch that
//! rereads Coupler's config when it changes. bar-anchor's `boot` and `link`
//! do the parts every drawer shares.

use crate::drawer::{Board, Msg, View};
use bar_anchor::{boot, link};
use coupler_core::model::Snapshot;
use coupler_core::protocol::{Event, SubKind};
use coupler_core::store::Event as LogEvent;
use gtk::glib;
use gtk::prelude::*;

pub fn main() -> glib::ExitCode {
    if boot::version_flag("coupler-board", &coupler_core::version()) {
        return glib::ExitCode::SUCCESS;
    }
    let app = boot::application("io.github.nathanielinman.Coupler");
    // `--shot <png> <snapshot.json> [devices|lights|pair|log]`: draws the drawer
    // for a saved snapshot into a PNG and exits, in a plain window, without
    // the daemon. A snapshot may carry a `log` list for the Log view.
    let args: Vec<String> = std::env::args().collect();
    let shot = args
        .iter()
        .position(|a| a == "--shot")
        .map(|i| args[i + 1..].to_vec());
    boot::on_activate_once(&app, move |app| {
        if shot.is_none() && !bar_anchor::drawer::layer_shell_available() {
            eprintln!("coupler-board: this compositor does not support wlr-layer-shell");
        }
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let board = Board::new(app, tx.clone(), shot.is_none());
        if let Some(a) = &shot {
            let out = a
                .first()
                .cloned()
                .unwrap_or_else(|| "coupler-board.png".into());
            let raw: Option<serde_json::Value> = a
                .get(1)
                .and_then(|f| std::fs::read_to_string(f).ok())
                .and_then(|t| serde_json::from_str(&t).ok());
            let snap: Option<Snapshot> = raw
                .as_ref()
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let Some(snap) = snap else {
                eprintln!(
                    "coupler-board: --shot <png> <snapshot.json> [devices|drives|lights|pair|log|unlock]"
                );
                app.quit();
                return;
            };
            let log: Vec<LogEvent> = raw
                .as_ref()
                .and_then(|v| v.get("log"))
                .and_then(|l| l.as_array())
                .map(|l| {
                    l.iter()
                        .filter_map(|e| {
                            Some(LogEvent {
                                device: e.get("id")?.as_str()?.into(),
                                name: e.get("name")?.as_str()?.into(),
                                at: e.get("at")?.as_u64()?,
                                what: e.get("what")?.as_str()?.into(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            board.set_log(log);
            let view_arg = a.get(2).map(String::as_str);
            if let Some(sv) = view_arg.filter(|s| s.starts_with("studio")) {
                board.load(snap);
                if let Some(hist_obj) = raw
                    .as_ref()
                    .and_then(|v| v.get("battery_history"))
                    .and_then(|h| h.as_object())
                {
                    let mut map = std::collections::HashMap::new();
                    for (id, arr) in hist_obj {
                        if let Some(items) = arr.as_array() {
                            let pts: Vec<crate::studio::BatteryPoint> = items
                                .iter()
                                .filter_map(|p| {
                                    Some(crate::studio::BatteryPoint {
                                        at: p.get("at")?.as_u64()?,
                                        percent: p.get("percent")?.as_u64()? as u8,
                                    })
                                })
                                .collect();
                            if !pts.is_empty() {
                                map.insert(id.clone(), pts);
                            }
                        }
                    }
                    board.studio.set_battery_history(map);
                }
                let view =
                    crate::studio::StudioView::parse(sv).unwrap_or(crate::studio::StudioView::Rig);
                board.studio.shoot(view, out.into(), app.clone());
            } else if view_arg == Some("unlock") {
                board.load(snap);
                board.set_view(View::Drives);
                if let Some(prompt) = board.unlock_prompt_snapshot() {
                    let dlg = crate::unlock_dialog::UnlockDialog::new(app, &board, &prompt, false);
                    board.shoot_widget(dlg.panel.clone().upcast(), out.into(), app.clone());
                } else {
                    board.show(None);
                    board.shoot(out.into(), app.clone());
                }
            } else {
                board.load(snap);
                let view = view_arg.and_then(View::parse).unwrap_or(View::Devices);
                // The view first: a hidden window runs no CSS transitions, so a
                // tab switched after the open would still look unselected.
                board.set_view(view);
                board.show(None);
                board.shoot(out.into(), app.clone());
            }
            let keep = board.clone();
            boot::run_loop(rx, (), move |msg| keep.handle(msg));
            return;
        }
        // One drawer open at a time across the apps; stay asleep while closed.
        let drawers = boot::join_drawers_when("coupler", board.drawer.open_flag(), &tx, || {
            Msg::OtherDrawerOpened
        });
        const IDLE_EXIT: std::time::Duration = std::time::Duration::from_secs(600);
        let weak_board = std::rc::Rc::downgrade(&board);
        board.drawer.enable_idle_exit(app, IDLE_EXIT, move || {
            weak_board.upgrade().is_none_or(|b| b.can_idle_exit())
        });
        let win_view = args.iter().position(|a| a == "--window").map(|i| {
            args.get(i + 1)
                .and_then(|v| crate::studio::StudioView::parse(v))
        });
        if let Some(view) = win_view {
            board.open_studio(view);
        }
        boot::on_terminate({
            let (drawer, app) = (board.drawer.clone(), app.clone());
            move || drawer.quit(&app)
        });
        let watches = {
            let tx = tx.clone();
            boot::watch_files([coupler_core::paths::config_file()], move || {
                let _ = tx.send_blocking(Msg::ConfigChanged);
            })
        };
        let sock = coupler_core::paths::socket_path();
        let hello = coupler_core::protocol::subscribe_line(SubKind::Board, None);
        link::follow(
            "coupler-board",
            move || link::connect_unix(&sock, &hello),
            |line| serde_json::from_str::<Event>(line).ok(),
            move |l| tx.send_blocking(Msg::Link(l)).is_ok(),
        );
        boot::run_loop(rx, (drawers, watches), move |msg| board.handle(msg));
    });
    app.run_with_args::<&str>(&[])
}
