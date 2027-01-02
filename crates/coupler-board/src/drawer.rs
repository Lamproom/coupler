//! The drawer: every device on the desk, from the bar's lamp.
//!
//! Four views: Devices (batteries and Bluetooth, connected first, with
//! Connect and Disconnect for paired Bluetooth devices, and the headset's
//! sidetone and EQ), Lights (on, off,
//! the presets, drift, sliders and each light), Pair (nearby Bluetooth
//! devices and passkey confirmation) and Log (connects and disconnects
//! from the history, read off the GTK thread). The keys are bar-anchor's
//! convention plus j and k to move, Enter to connect or disconnect, and l
//! for the lights.

use bar_anchor::Anchor;
use bar_anchor::drawer::{Close, Drawer, Opening, Options, Presence, ToggleAction};
use bar_anchor::keys::{self, Nav, NavKeys, Press};
use bar_anchor::kit;
use bar_anchor::link::Link;
use bar_anchor::widgets::{self, Footer, Header, Notice, Status, Tabs, Tone, label};
use coupler_core::config::{Config, Preset, kelvin};
use coupler_core::headset::{self, Tuning};
use coupler_core::model::{
    AdapterState, Device, Kind, Level, LinkRole, LinkTransport, Nearby, Snapshot, Via,
};
use coupler_core::paths::on_path;
use coupler_core::protocol::{Event, HeadsetAction, LightAction, Request};
use coupler_core::store::Event as LogEvent;
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Instant;

pub enum Msg {
    /// Another app's drawer opened: close this one.
    OtherDrawerOpened,
    /// The daemon's subscription: up again, an event, or gone.
    Link(Link<Event>),
    ConfigChanged,
    /// A request finished: what to say, and the device it was about.
    Done {
        id: Option<String>,
        said: Result<String, String>,
    },
    /// The log, read off the GTK thread.
    Log(Vec<LogEvent>),
    /// History for one device (Device Details view).
    DeviceLog(String, Vec<LogEvent>),
}

struct HeldForget {
    id: String,
    hold: widgets::Hold<u32>,
    bar: gtk::ProgressBar,
}

/// Coupler's own widgets, over bar-anchor's look.
pub const APP_CSS: &str = include_str!("style.css");

/// How far back the Log view reaches, and how much it shows.
const LOG_DAYS: u64 = 14;
const LOG_ROWS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Devices,
    Drives,
    Lights,
    Pair,
    Log,
}

impl View {
    const ALL: [View; 5] = [
        View::Devices,
        View::Drives,
        View::Lights,
        View::Pair,
        View::Log,
    ];

    fn label(self) -> &'static str {
        match self {
            View::Devices => "Devices",
            View::Drives => "Drives",
            View::Lights => "Lights",
            View::Pair => "Pair",
            View::Log => "Log",
        }
    }

    pub fn parse(s: &str) -> Option<View> {
        match s {
            "devices" => Some(View::Devices),
            "drives" | "volumes" => Some(View::Drives),
            "lights" => Some(View::Lights),
            "pair" => Some(View::Pair),
            "log" => Some(View::Log),
            _ => None,
        }
    }
}

/// The tooltip, and the name a screen reader reads instead of a glyph.
pub(crate) fn describe(w: &impl IsA<gtk::Widget>, tip: &str) {
    w.set_tooltip_text(Some(tip));
    w.upcast_ref::<gtk::Widget>()
        .update_property(&[gtk::accessible::Property::Label(tip)]);
}

pub(crate) fn set_class(w: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        w.add_css_class(class);
    } else {
        w.remove_css_class(class);
    }
}

fn status_of(l: Level) -> Status {
    match l {
        Level::Red => Status::Stop,
        Level::Amber => Status::Caution,
        Level::Frost => Status::Frost,
        Level::Quiet => Status::Go,
    }
}

/// `Bluetooth`, `base station`, `UPower`.
fn via(d: &Device) -> &'static str {
    match d.via {
        Via::Bluetooth => "Bluetooth",
        Via::BaseStation => "base station",
        Via::Upower => "receiver",
        Via::Network => "network",
        Via::Switchyard => "Switchyard",
        Via::Unknown => "",
    }
}

/// `connected 2h`, `not connected since 22:41`.
fn since(d: &Device, now: u64) -> String {
    let ago = coupler_core::time::ago(now, d.since);
    if d.connected {
        if ago == "now" {
            "connected just now".into()
        } else {
            format!("connected {ago}")
        }
    } else if d.via == Via::BaseStation {
        "headset off".into()
    } else if d.via == Via::Switchyard {
        "offline".into()
    } else {
        "not connected".into()
    }
}

struct Tile {
    id: String,
    root: gtk::Box,
}

#[derive(Default)]
struct ClockLabels {
    scan: Option<(gtk::Label, u64)>,
    confirm: Option<(gtk::Label, u64)>,
    pin: Option<(gtk::Label, u64)>,
}

pub struct Board {
    pub drawer: Rc<Drawer>,
    app: gtk::Application,
    tx: async_channel::Sender<Msg>,
    snap: RefCell<Option<Snapshot>>,
    cfg: RefCell<Config>,
    online: Cell<bool>,

    header: Header,
    notice: Notice,
    tabs: Tabs<View>,
    view: Cell<View>,
    scroll: gtk::ScrolledWindow,
    list: gtk::Box,
    panel: gtk::Box,
    footer: Footer,

    tiles: RefCell<Vec<Tile>>,
    selected: RefCell<Option<String>>,
    /// Tracks whether a passkey confirmation was already shown so arrival clears selection once.
    had_confirm: Cell<bool>,
    /// Devices a connect or disconnect is under way for.
    busy: RefCell<HashSet<String>>,
    /// The lights are being switched.
    lights_busy: Cell<bool>,
    /// What the list was last drawn from, so a snapshot that changes
    /// nothing shown leaves it (and its scroll and hover) alone.
    rendered: RefCell<String>,
    log: RefCell<Vec<LogEvent>>,
    /// Drawing a screenshot: nothing is read from disk.
    shooting: Cell<bool>,
    /// The Lights tab's sliders: the levels being tuned, once touched.
    tune: RefCell<Option<Preset>>,
    /// Bumped on every slider move; a send waits until it stops.
    tune_gen: Cell<u64>,
    /// The sidetone and EQ preset picked here that the daemon has not
    /// confirmed yet.
    headset: Cell<Tuning>,
    /// Bumped on every sidetone move; a send waits until it stops.
    sidetone_gen: Cell<u64>,
    /// Bumped on every EQ pick: only the newest one's answer counts.
    eq_gen: Cell<u64>,
    /// Until then a snapshot does not rebuild the list, so a drag is not cut
    /// off. A rebuild asked for (`rendered` cleared) goes ahead.
    tuning_until: Cell<Option<std::time::Instant>>,
    /// Active Device Details view id (shown inline on the Devices tab).
    detail: RefCell<Option<String>>,
    /// Per-device connect history shown in Device Details.
    detail_log: RefCell<Vec<LogEvent>>,
    /// Auto-trust paired devices toggle (Pair tab).
    auto_trust: Cell<bool>,
    /// Whether unnamed BLE devices are expanded on the Pair tab.
    show_unnamed: Cell<bool>,
    /// Kept alive across snapshot redraws while a PIN/passkey prompt is open.
    pin_entry: RefCell<Option<((String, bool), gtk::Entry)>>,
    /// Active hold-to-forget guard on Device Details.
    hold: RefCell<Option<HeldForget>>,
    /// The Forget button's visible progress bar, for keyboard `f` holds.
    forget_bar: RefCell<Option<gtk::ProgressBar>>,
    /// Tick source id for hold-to-forget progress animation.
    hold_tick: Cell<bool>,
    /// Active countdown labels updated in place without rebuilding the list.
    clock_labels: RefCell<ClockLabels>,
    /// Periodic countdown tick while a timed passkey/PIN/scan is live.
    clock_tick: Cell<bool>,
    /// Volumes armed for two-click Lazy Umount confirmation.
    lazy_armed: RefCell<HashSet<String>>,
    /// Live flush progress labels updated in place without rebuilding widgets.
    flush_labels: RefCell<std::collections::HashMap<String, gtk::Label>>,
    /// Active centered LUKS unlock overlay dialog.
    unlock_dlg: RefCell<Option<Rc<crate::unlock_dialog::UnlockDialog>>>,
    /// Tier 5 Desk Rig Studio window.
    pub studio: Rc<crate::studio::StudioWindow>,
}

impl Board {
    /// `layer` false draws into a plain window, for screenshots.
    pub fn new(app: &gtk::Application, tx: async_channel::Sender<Msg>, layer: bool) -> Rc<Board> {
        let (cfg, cfg_error) = Config::load();
        let header = Header::new("COUPLER");
        header.lamp.set_text(coupler_core::bar::BLUETOOTH);
        header.set_tone(Status::Idle, "quiet");
        let open_btn = gtk::Button::with_label("Open");
        open_btn.add_css_class("flat-chip");
        open_btn.add_css_class("open-mode-btn");
        open_btn.set_focus_on_click(false);
        open_btn.set_valign(gtk::Align::Center);
        describe(&open_btn, "Open Desk Rig Studio (O)");
        header.root.append(&open_btn);
        let notice = Notice::new();
        notice
            .widget()
            .set_accessible_role(gtk::AccessibleRole::Alert);
        if let Some(e) = cfg_error {
            notice.set_standing(Some((
                &format!("Config problem, using defaults: {e}"),
                Tone::Error,
            )));
        }
        let items: Vec<(View, &str)> = View::ALL.iter().map(|v| (*v, v.label())).collect();
        let tabs = Tabs::new(&items, true);
        // Five tabs in 400 px.
        tabs.set_compact(true);
        tabs.select(View::Devices);

        let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
        list.add_css_class("devices");
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_hscrollbar_policy(gtk::PolicyType::Never);
        scroll.set_propagate_natural_height(true);
        scroll.set_child(Some(&list));

        let footer = Footer::new();
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
        panel.add_css_class("panel");
        panel.append(&header.root);
        panel.append(notice.widget());
        panel.append(tabs.widget());
        panel.append(&scroll);
        panel.append(footer.widget());

        let mut options = Options::new("coupler", "Coupler");
        options.layer &= layer;
        options.join_drawers = layer;
        options.plain_size = (cfg.drawer.width as i32 + 48, 900);
        options.width = cfg.drawer.width;
        options.max_height = cfg.drawer.max_height;
        options.gap = cfg.drawer.gap;
        let drawer = Drawer::new(app, &panel, options);
        drawer.window().add_css_class("coupler");
        bar_anchor::look::install(
            drawer.window(),
            "coupler",
            APP_CSS,
            Some(coupler_core::paths::style_file()),
        );
        bar_anchor::look::set_font(cfg.theme.font.as_deref());

        let studio_tx = tx.clone();
        let studio_cfg = cfg.clone();
        let studio = crate::studio::StudioWindow::new(
            app,
            Rc::new(move |req, id| {
                let tx = studio_tx.clone();
                std::thread::spawn(move || {
                    let said = match coupler_core::protocol::request(&req) {
                        Ok(r) => match r.error {
                            Some(e) => Err(e),
                            None => Ok(r.message.unwrap_or_default()),
                        },
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send_blocking(Msg::Done { id, said });
                });
            }),
            studio_cfg,
        );
        let b = Rc::new(Board {
            drawer,
            app: app.clone(),
            tx,
            snap: RefCell::new(None),
            cfg: RefCell::new(cfg),
            online: Cell::new(false),
            header,
            notice,
            tabs,
            view: Cell::new(View::Devices),
            scroll,
            list,
            panel,
            footer,
            tiles: RefCell::new(vec![]),
            selected: RefCell::new(None),
            had_confirm: Cell::new(false),
            busy: RefCell::new(HashSet::new()),
            lights_busy: Cell::new(false),
            rendered: RefCell::new(String::new()),
            log: RefCell::new(vec![]),
            shooting: Cell::new(!layer),
            tune: RefCell::new(None),
            tune_gen: Cell::new(0),
            headset: Cell::new(Tuning::default()),
            sidetone_gen: Cell::new(0),
            eq_gen: Cell::new(0),
            tuning_until: Cell::new(None),
            detail: RefCell::new(None),
            detail_log: RefCell::new(vec![]),
            auto_trust: Cell::new(true),
            show_unnamed: Cell::new(false),
            pin_entry: RefCell::new(None),
            hold: RefCell::new(None),
            forget_bar: RefCell::new(None),
            hold_tick: Cell::new(false),
            clock_labels: RefCell::new(ClockLabels::default()),
            clock_tick: Cell::new(false),
            lazy_armed: RefCell::new(HashSet::new()),
            flush_labels: RefCell::new(std::collections::HashMap::new()),
            unlock_dlg: RefCell::new(None),
            studio,
        });
        let w = Rc::downgrade(&b);
        open_btn.connect_clicked(move |_| {
            if let Some(board) = w.upgrade() {
                board.open_studio(None);
            }
        });
        b.connect();
        b
    }

    fn connect(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        self.tabs.connect_selected(move |v| {
            if let Some(b) = w.upgrade() {
                b.set_view(v);
            }
        });
        let w = Rc::downgrade(self);
        self.drawer.on_close(move |_| {
            if let Some(b) = w.upgrade() {
                b.cancel_hold();
                b.tuning_until.set(None);
                b.lazy_armed.borrow_mut().clear();
                if !b.shooting.get() && b.view.get() == View::Pair {
                    b.send(Request::Discover { on: false }, Some("discover".into()));
                }
            }
        });
        if !self.shooting.get() {
            self.drawer.set_presence(Presence::new(|open| {
                let _ = coupler_core::protocol::request(&Request::BoardVisible { open });
            }));
        }
        let w = Rc::downgrade(self);
        let keys = keys::attach(self.drawer.window(), move |press| match w.upgrade() {
            Some(b) => b.key(press),
            None => glib::Propagation::Proceed,
        });
        let w = Rc::downgrade(self);
        keys.connect_released(move |code| {
            if let Some(b) = w.upgrade()
                && b.hold
                    .borrow()
                    .as_ref()
                    .is_some_and(|h| h.hold.held_by(&code))
            {
                b.cancel_hold();
            }
        });
        let w = Rc::downgrade(self);
        keys.connect_inactive(move || {
            if let Some(b) = w.upgrade() {
                b.cancel_hold();
            }
        });
    }

    /// Sends a request off the GTK thread; what it did comes back as
    /// [`Msg::Done`].
    fn send(&self, req: Request, id: Option<String>) {
        if self.shooting.get() {
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let said = match coupler_core::protocol::request(&req) {
                Ok(r) => match r.error {
                    Some(e) => Err(e),
                    None => Ok(r.message.unwrap_or_default()),
                },
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send_blocking(Msg::Done { id, said });
        });
    }

    pub fn handle(self: &Rc<Self>, msg: Msg) {
        match msg {
            Msg::OtherDrawerOpened => {
                self.drawer.close(Close::OtherDrawer);
            }
            Msg::Link(Link::Up) => {
                self.drawer.reconnected();
            }
            Msg::Link(Link::Down) => {
                self.online.set(false);
                self.notice.set_offline(Some(
                    "Coupler's daemon is not running. A click on the lamp starts it again.",
                ));
            }
            Msg::Link(Link::Event(e)) => self.event(e),
            Msg::ConfigChanged => {
                let cfg = match Config::load() {
                    (cfg, None) => {
                        self.notice.set_standing(None);
                        cfg
                    }
                    (_, Some(e)) => {
                        self.notice.set_standing(Some((
                            &format!("Config problem, not applied: {e}"),
                            Tone::Error,
                        )));
                        self.cfg.borrow().clone()
                    }
                };
                bar_anchor::look::set_font(cfg.theme.font.as_deref());
                self.drawer
                    .set_geometry(cfg.drawer.width, cfg.drawer.max_height, cfg.drawer.gap);
                self.studio.set_config(cfg.clone());
                *self.cfg.borrow_mut() = cfg;
            }
            Msg::Done { id, said } => {
                let mut rebuild = true;
                match id.as_deref() {
                    None => self.lights_busy.set(false),
                    Some("phone_mirror") => {
                        if said.is_ok() {
                            self.hide();
                        }
                    }
                    Some("save") => {
                        self.lights_busy.set(false);
                        if let Ok(ref m) = said {
                            *self.tune.borrow_mut() = None;
                            let name = m.strip_prefix("saved ").unwrap_or(m);
                            self.notice.flash(
                                &format!("Saved to {name} in config.toml"),
                                Tone::Info,
                                Tone::Info.lasts(),
                            );
                        }
                    }
                    // Sent on opening or changing tabs: what they found comes
                    // as a snapshot, and a rebuild here could end a drag.
                    Some("diag" | "discover") => rebuild = false,
                    // The sliders show it already, and the snapshot with it
                    // may come after this.
                    Some("tune") => rebuild = false,
                    Some(id) if id.starts_with("eq:") => {
                        let newest = id == format!("eq:{}", self.eq_gen.get());
                        if newest {
                            self.headset.set(Tuning {
                                eq: None,
                                ..self.headset.get()
                            });
                        }
                        // Refused: back to what it was.
                        rebuild = newest && said.is_err();
                    }
                    Some(id) if id.starts_with("sidetone:") => {
                        let newest = id == format!("sidetone:{}", self.sidetone_gen.get());
                        if newest {
                            self.headset.set(Tuning {
                                sidetone: None,
                                ..self.headset.get()
                            });
                        }
                        rebuild = newest && said.is_err();
                    }
                    Some(id) if id.starts_with("forget:") => {
                        self.busy.borrow_mut().remove(id);
                        if let Ok(ref m) = said {
                            *self.detail.borrow_mut() = None;
                            self.notice.flash(m, Tone::Info, Tone::Info.lasts());
                        }
                    }
                    Some(id) => {
                        self.busy.borrow_mut().remove(id);
                        if let Ok(ref m) = said
                            && !m.is_empty()
                            && (matches!(
                                id,
                                "reset" | "force_central" | "trust" | "repair" | "pair"
                            ) || id.starts_with("drv:"))
                        {
                            self.notice.flash(m, Tone::Info, Tone::Info.lasts());
                        }
                    }
                }
                if let Err(ref e) = said
                    && id.as_deref() != Some("diag")
                {
                    if matches!(id.as_deref(), Some("pair") | Some("repair"))
                        && e.contains("pairing cancelled")
                    {
                        self.notice
                            .flash("Pairing cancelled", Tone::Info, Tone::Info.lasts());
                    } else {
                        self.notice.flash(e, Tone::Error, Tone::Error.lasts());
                    }
                    self.studio.flash(e, Tone::Error);
                } else if let Ok(ref m) = said
                    && !m.is_empty()
                    && (m.starts_with("scene ")
                        || m.starts_with("saved ")
                        || m.starts_with("deleted ")
                        || m.starts_with("mat ")
                        || m.starts_with("camera "))
                {
                    self.studio.flash(m, Tone::Info);
                }
                if rebuild {
                    self.rendered.borrow_mut().clear();
                    self.render();
                }
            }
            Msg::Log(events) => {
                *self.log.borrow_mut() = events;
                if self.view.get() == View::Log && (self.drawer.is_open() || self.shooting.get()) {
                    self.rendered.borrow_mut().clear();
                    self.render();
                }
            }
            Msg::DeviceLog(dev_id, events) => {
                if self.detail.borrow().as_deref() == Some(dev_id.as_str()) {
                    *self.detail_log.borrow_mut() = events;
                    self.rendered.borrow_mut().clear();
                    self.render();
                }
            }
        }
    }

    fn event(self: &Rc<Self>, e: Event) {
        match e {
            Event::Snapshot { snapshot } => self.load(*snapshot),
            Event::Show { anchor, tab } => {
                if let Some(t) = tab.as_deref().and_then(View::parse) {
                    self.set_view(t);
                }
                self.show(anchor);
            }
            Event::Toggle { anchor, tab } => {
                if let Some(t) = tab.as_deref().and_then(View::parse)
                    && self.view.get() != t
                    && self.drawer.is_open()
                {
                    self.set_view(t);
                    return;
                }
                match self.drawer.toggle(true) {
                    ToggleAction::Hide => self.hide(),
                    ToggleAction::Open | ToggleAction::Switch => {
                        if let Some(t) = tab.as_deref().and_then(View::parse) {
                            self.set_view(t);
                        }
                        self.show(anchor);
                    }
                    ToggleAction::Ignore => {}
                }
            }
            Event::Hide => self.hide(),
            Event::Open { view } => {
                self.open_studio(view.as_deref().and_then(crate::studio::StudioView::parse));
            }
            Event::Quit => self.drawer.exit(0),
        }
    }

    pub fn load(self: &Rc<Self>, s: Snapshot) {
        if !self.online.replace(true) {
            self.notice.set_offline(None);
        }
        let prompt = s.unlock_prompt.clone();
        self.studio.load(s.clone());
        *self.snap.borrow_mut() = Some(s);
        if !self.shooting.get() {
            self.sync_unlock_dialog(prompt);
        }
        if self.drawer.is_open() || self.shooting.get() {
            self.render();
        }
    }

    pub fn unlock_prompt_snapshot(&self) -> Option<coupler_core::drives::UnlockPrompt> {
        self.snap
            .borrow()
            .as_ref()
            .and_then(|s| s.unlock_prompt.clone())
    }

    fn sync_unlock_dialog(self: &Rc<Self>, prompt: Option<coupler_core::drives::UnlockPrompt>) {
        match prompt {
            Some(p) => {
                let mut slot = self.unlock_dlg.borrow_mut();
                if let Some(dlg) = slot.as_ref()
                    && dlg.volume_id == p.volume_id
                {
                    dlg.update(&p);
                    return;
                }
                if let Some(old) = slot.take() {
                    old.close();
                }
                *slot = Some(crate::unlock_dialog::UnlockDialog::new(
                    &self.app,
                    self,
                    &p,
                    !self.shooting.get(),
                ));
            }
            None => {
                if let Some(old) = self.unlock_dlg.borrow_mut().take() {
                    old.close();
                }
            }
        }
    }

    /// For screenshots: the log comes from the caller, not the disk.
    pub fn set_log(&self, events: Vec<LogEvent>) {
        *self.log.borrow_mut() = events;
    }

    /// Whether the drawer is idle enough to exit while closed.
    pub fn can_idle_exit(&self) -> bool {
        !self.studio.is_open()
            && !self.lights_busy.get()
            && self.busy.borrow().is_empty()
            && self.hold.borrow().is_none()
            && self.unlock_dlg.borrow().is_none()
            && self.snap.borrow().as_ref().is_none_or(|s| {
                s.pairing.busy.is_none()
                    && s.pairing.confirm.is_none()
                    && s.pairing.pin.is_none()
                    && s.flushing_drives() == 0
                    && s.unlock_prompt.is_none()
            })
    }

    fn focus_pin_entry(&self) {
        if self.view.get() != View::Pair {
            return;
        }
        if let Some((_, entry)) = self.pin_entry.borrow().as_ref()
            && entry.root().is_some()
        {
            entry.grab_focus();
            entry.set_position(-1);
        }
    }

    pub fn open_studio(self: &Rc<Self>, view: Option<crate::studio::StudioView>) {
        self.hide();
        self.studio.open(view);
    }

    pub fn show(self: &Rc<Self>, anchor: Option<Anchor>) {
        let w = Rc::downgrade(self);
        self.drawer.open(anchor, move |opening| {
            if let Some(b) = w.upgrade() {
                if opening == Opening::Fresh {
                    let has_prompt =
                        b.snap.borrow().as_ref().is_some_and(|s| {
                            s.pairing.pin.is_some() || s.pairing.confirm.is_some()
                        });
                    if has_prompt && !b.shooting.get() {
                        *b.detail.borrow_mut() = None;
                        *b.forget_bar.borrow_mut() = None;
                        b.view.set(View::Pair);
                        b.tabs.select(View::Pair);
                    }
                    *b.selected.borrow_mut() = None;
                    b.scroll.vadjustment().set_value(0.0);
                    if !b.shooting.get() {
                        b.send(Request::RefreshDiagnostics, Some("diag".into()));
                        let allow_scan = b.snap.borrow().as_ref().is_none_or(|s| {
                            s.pairing.busy.is_none() && s.pairing.error.is_none() && !has_prompt
                        });
                        if b.view.get() == View::Pair && allow_scan {
                            b.send(Request::Discover { on: true }, Some("discover".into()));
                        }
                    }
                    b.rendered.borrow_mut().clear();
                    b.want_log();
                }
                b.render();
            }
        });
        // bar-anchor clears focus after mapping; restore PIN focus afterwards.
        self.focus_pin_entry();
    }

    fn hide(self: &Rc<Self>) {
        self.cancel_hold();
        self.lazy_armed.borrow_mut().clear();
        self.drawer.close(Close::Asked);
    }

    pub fn set_view(self: &Rc<Self>, v: View) {
        self.set_view_inner(v, true);
    }

    fn set_view_inner(self: &Rc<Self>, v: View, send_discover: bool) {
        self.cancel_hold();
        if v != View::Devices {
            *self.detail.borrow_mut() = None;
            *self.forget_bar.borrow_mut() = None;
        }
        if v != View::Drives {
            self.lazy_armed.borrow_mut().clear();
        }
        let was = self.view.replace(v);
        // Discovery runs while the Pair tab is open (unless busy or showing an unread error).
        if send_discover
            && was != v
            && (v == View::Pair || was == View::Pair)
            && !self.shooting.get()
        {
            let on = v == View::Pair;
            let allow_scan = !on
                || self
                    .snap
                    .borrow()
                    .as_ref()
                    .is_none_or(|s| s.pairing.busy.is_none() && s.pairing.error.is_none());
            if allow_scan {
                self.send(Request::Discover { on }, Some("discover".into()));
            }
        }
        self.tabs.select(v);
        *self.selected.borrow_mut() = None;
        self.scroll.vadjustment().set_value(0.0);
        if v == View::Log {
            self.want_log();
        }
        self.rendered.borrow_mut().clear();
        self.render();
        if v == View::Pair {
            self.focus_pin_entry();
        }
    }

    fn open_detail(self: &Rc<Self>, id: String) {
        self.cancel_hold();
        *self.detail.borrow_mut() = Some(id.clone());
        self.detail_log.borrow_mut().clear();
        *self.selected.borrow_mut() = None;
        self.scroll.vadjustment().set_value(0.0);
        if !self.shooting.get() {
            self.send(Request::RefreshDiagnostics, Some("diag".into()));
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let since = coupler_core::now_ms().saturating_sub(LOG_DAYS * 86_400_000);
                let events = coupler_core::store::Store::open_read(&coupler_core::paths::db_file())
                    .ok()
                    .flatten()
                    .and_then(|s| s.events_for(&id, since, 6).ok())
                    .unwrap_or_default();
                let _ = tx.send_blocking(Msg::DeviceLog(id, events));
            });
        }
        self.rendered.borrow_mut().clear();
        self.render();
    }

    fn close_detail(self: &Rc<Self>) {
        self.cancel_hold();
        *self.detail.borrow_mut() = None;
        *self.forget_bar.borrow_mut() = None;
        *self.selected.borrow_mut() = None;
        self.rendered.borrow_mut().clear();
        self.render();
    }

    fn start_hold(self: &Rc<Self>, id: String, key: Option<u32>, bar: gtk::ProgressBar) {
        *self.hold.borrow_mut() = Some(HeldForget {
            id,
            hold: widgets::Hold::new(key, Instant::now(), widgets::HOLD),
            bar,
        });
        if !self.hold_tick.replace(true) {
            let w = Rc::downgrade(self);
            glib::timeout_add_local(std::time::Duration::from_millis(33), move || {
                let Some(b) = w.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if b.tick_hold() {
                    glib::ControlFlow::Continue
                } else {
                    b.hold_tick.set(false);
                    glib::ControlFlow::Break
                }
            });
        }
    }

    fn cancel_hold(&self) {
        if let Some(h) = self.hold.borrow_mut().take() {
            h.bar.set_fraction(0.0);
        }
    }

    fn tick_hold(self: &Rc<Self>) -> bool {
        let done = {
            let hold = self.hold.borrow();
            let Some(h) = hold.as_ref() else {
                return false;
            };
            if h.bar.root().is_none() {
                drop(hold);
                self.cancel_hold();
                return false;
            }
            let now = Instant::now();
            h.bar.set_fraction(h.hold.progress(now));
            h.hold.done(now)
        };
        if done && let Some(h) = self.hold.borrow_mut().take() {
            h.bar.set_fraction(0.0);
            let tag = format!("forget:{}", h.id);
            self.busy.borrow_mut().insert(tag.clone());
            self.send(Request::Forget { id: h.id }, Some(tag));
            return false;
        }
        true
    }

    fn update_clocks(&self) {
        let now = coupler_core::now_ms();
        let clocks = self.clock_labels.borrow();
        if let Some((lbl, until)) = &clocks.scan {
            let left = until.saturating_sub(now) / 1000;
            lbl.set_text(&format!("Scanning \u{b7} {}:{:02}", left / 60, left % 60));
        }
        if let Some((lbl, deadline)) = &clocks.confirm {
            let left = deadline.saturating_sub(now) / 1000;
            lbl.set_text(&format!("{left}s"));
        }
        if let Some((lbl, deadline)) = &clocks.pin {
            let left = deadline.saturating_sub(now) / 1000;
            lbl.set_text(&format!("{left}s"));
        }
    }

    fn ensure_clock_tick(self: &Rc<Self>, active: bool) {
        if !active || self.shooting.get() || self.clock_tick.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_local(std::time::Duration::from_secs(1), move || {
            let Some(b) = w.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let keep = b.drawer.is_open()
                && b.snap.borrow().as_ref().is_some_and(|s| {
                    s.pairing.discovering || s.pairing.confirm.is_some() || s.pairing.pin.is_some()
                });
            if !keep {
                b.clock_tick.set(false);
                return glib::ControlFlow::Break;
            }
            b.update_clocks();
            glib::ControlFlow::Continue
        });
    }

    fn want_log(&self) {
        if !should_load_log(self.view.get(), self.shooting.get()) {
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let since = coupler_core::now_ms().saturating_sub(LOG_DAYS * 86_400_000);
            let events = coupler_core::store::Store::open_read(&coupler_core::paths::db_file())
                .ok()
                .flatten()
                .and_then(|s| s.events(since, LOG_ROWS).ok())
                .unwrap_or_default();
            let _ = tx.send_blocking(Msg::Log(events));
        });
    }

    fn render(self: &Rc<Self>) {
        let snap = self.snap.borrow().clone();
        let Some(s) = snap else {
            self.header.set_sub("waiting for the daemon");
            return;
        };
        self.render_header(&s);
        let low = s.low() as u32;
        self.tabs.set_badge(
            View::Devices,
            (low > 0).then_some(low),
            s.level == Level::Red,
        );
        self.tabs.set_visible(View::Lights, s.lights.configured > 0);
        let pair_alert = s.pairing.confirm.is_some() || s.pairing.pin.is_some();
        self.tabs
            .set_badge(View::Pair, pair_alert.then_some(1), true);
        let blocked = s.blocked_drives() as u32;
        let error_count = s
            .volumes
            .iter()
            .filter(|v| v.state == coupler_core::drives::VolumeState::Error)
            .count() as u32;
        let flushing = s.flushing_drives() as u32;
        let held_or_locked = s
            .volumes
            .iter()
            .filter(|v| {
                matches!(
                    v.state,
                    coupler_core::drives::VolumeState::Locked
                        | coupler_core::drives::VolumeState::HeldWhileLocked
                )
            })
            .count() as u32;
        let drv_badge = blocked + error_count + flushing + held_or_locked;
        self.tabs.set_badge(
            View::Drives,
            (drv_badge > 0).then_some(drv_badge),
            blocked > 0 || error_count > 0,
        );
        let in_detail = self.view.get() == View::Devices && self.detail.borrow().is_some();
        self.footer.set_hints(if in_detail {
            &[
                ("Esc", "back"),
                ("c", "conn"),
                ("t", "trust"),
                ("hold f", "forget"),
            ]
        } else {
            match self.view.get() {
                View::Devices => &[
                    ("j/k", "move"),
                    ("\u{23ce}", "connect"),
                    ("i", "info"),
                    ("p", "pair"),
                    ("Esc", ""),
                ],
                View::Drives => &[
                    ("j/k", "move"),
                    ("e", "eject"),
                    ("u", "unlock"),
                    ("Esc", ""),
                ],
                View::Lights => &[
                    ("j/k", "move"),
                    ("\u{23ce}", "set"),
                    ("l", "lights"),
                    ("Esc", ""),
                ],
                View::Pair => &[
                    ("j/k", "move"),
                    ("\u{23ce}", "pair"),
                    ("r", "scan"),
                    ("Esc", ""),
                ],
                View::Log => &[("l", "lights"), ("Esc", "")],
            }
        });
        let tick_needed =
            s.pairing.discovering || s.pairing.confirm.is_some() || s.pairing.pin.is_some();
        self.ensure_clock_tick(tick_needed);
        let has_confirm = s.pairing.confirm.is_some();
        if has_confirm && !self.had_confirm.replace(true) {
            *self.selected.borrow_mut() = None;
        } else if !has_confirm {
            self.had_confirm.set(false);
        }
        // Exclude fast-changing flush counters from the rebuild signature so
        // 200ms sync updates edit the label in place without dropping clicks.
        let mut sig_snap = s.clone();
        for v in &mut sig_snap.volumes {
            v.flush = None;
        }
        // A scan reports every nearby device's signal about once a second:
        // rebuild for a change you could see, and not for rows in a fold.
        for n in &mut sig_snap.pairing.nearby {
            n.rssi = n.rssi.map(|r| r / 5);
        }
        if !self.show_unnamed.get() {
            for n in &mut sig_snap.pairing.unnamed {
                n.rssi = None;
            }
        }
        self.lazy_armed.borrow_mut().retain(|id| {
            s.volumes
                .iter()
                .any(|v| v.id == *id && v.state == coupler_core::drives::VolumeState::EjectBlocked)
        });
        let sig = format!(
            "{:?}|{:?}|{}|{}|{:?}|{:?}|{:?}|{}|{}|{}",
            self.view.get(),
            self.detail.borrow(),
            self.auto_trust.get(),
            self.show_unnamed.get(),
            sig_snap,
            self.busy.borrow(),
            self.lazy_armed.borrow(),
            self.lights_busy.get(),
            self.log.borrow().len(),
            self.detail_log.borrow().len()
        );
        // Mid-drag on a slider: rebuild once it settles.
        if let Some(until) = self.tuning_until.get() {
            let now = std::time::Instant::now();
            if until > now && !self.rendered.borrow().is_empty() {
                let w = Rc::downgrade(self);
                glib::timeout_add_local_once(until - now, move || {
                    if let Some(b) = w.upgrade() {
                        b.render();
                    }
                });
                return;
            }
            self.tuning_until.set(None);
        }
        if *self.rendered.borrow() != sig {
            *self.rendered.borrow_mut() = sig;
            *self.clock_labels.borrow_mut() = ClockLabels::default();
            if s.pairing.pin.is_none() {
                *self.pin_entry.borrow_mut() = None;
            }
            match self.view.get() {
                View::Devices => {
                    let detail_id = self.detail.borrow().clone();
                    if let Some(id) = detail_id {
                        if let Some(d) = s.device(&id).cloned() {
                            self.build_detail(&d, &s);
                        } else {
                            *self.detail.borrow_mut() = None;
                            *self.forget_bar.borrow_mut() = None;
                            self.build_devices(&s);
                        }
                    } else {
                        self.build_devices(&s);
                    }
                }
                View::Drives => self.build_drives(&s),
                View::Lights => self.build_lights(&s),
                View::Pair => self.build_pair(&s),
                View::Log => self.build_log(),
            }
        }
        self.update_flush_labels(&s);
        let sel_id = self.selected.borrow().clone();
        if let Some(id) = sel_id
            && !self.tiles.borrow().iter().any(|t| t.id == id)
        {
            *self.selected.borrow_mut() = None;
        }
        self.mark_selected();
    }

    fn render_header(&self, s: &Snapshot) {
        let lamp = s.lamp.as_deref().and_then(|id| s.device(id));
        self.header.lamp.set_text(match lamp {
            Some(d) => d.kind.glyph(),
            None if s.bluetooth != Some(true) => coupler_core::bar::BLUETOOTH_OFF,
            None => coupler_core::bar::BLUETOOTH,
        });
        let drives = s.drives_state();
        let (status, chip) = if s.pairing.confirm.is_some() {
            (Status::Caution, "confirm passkey")
        } else if s.pairing.pin.is_some() {
            (Status::Caution, "enter PIN")
        } else if s.pairing.error.is_some() && self.view.get() == View::Pair {
            (Status::Stop, "pair failed")
        } else if s
            .adapter
            .as_ref()
            .is_some_and(|a| a.state == AdapterState::FirmwareStuck)
        {
            (Status::Stop, "adapter fault")
        } else if s.pairing.discovering && self.view.get() == View::Pair {
            (Status::Frost, "scanning")
        } else if drives.level() > s.level {
            (status_of(drives.level()), drives.words())
        } else if s.level == Level::Quiet && s.bluetooth != Some(true) {
            (
                Status::Idle,
                match s.bluetooth {
                    None => "no Bluetooth",
                    _ => "Bluetooth off",
                },
            )
        } else {
            match s.level {
                Level::Red => (Status::Stop, "nearly empty"),
                Level::Amber => (Status::Caution, amber_chip(s)),
                Level::Frost => (Status::Frost, "charging"),
                Level::Quiet => (Status::Idle, "all good"),
            }
        };
        self.header.set_tone(status, chip);
        let devices: Vec<&Device> = s
            .devices
            .iter()
            .filter(|d| d.kind != Kind::Lights)
            .collect();
        let connected = devices.iter().filter(|d| d.connected).count();
        let mut sub = match connected {
            0 => "nothing connected".to_string(),
            1 => "1 device".to_string(),
            n => format!("{n} devices"),
        };
        match s.low() {
            0 => {}
            n => sub.push_str(&format!(" \u{b7} {n} low")),
        }
        if s.lights.configured > 0 {
            sub.push_str(if s.lights.on {
                " \u{b7} lights on"
            } else {
                " \u{b7} lights off"
            });
        }
        self.header.set_sub(&sub);
    }

    fn section(&self, text: &str) {
        let l = label(text, &["section"]);
        l.add_css_class("group");
        self.list.append(&l);
    }

    fn push_tile(&self, id: String, root: &gtk::Box) {
        self.list.append(root);
        self.tiles.borrow_mut().push(Tile {
            id,
            root: root.clone(),
        });
    }

    pub(crate) fn append_list(&self, w: &impl IsA<gtk::Widget>) {
        self.list.append(w);
    }

    pub(crate) fn section_heading(&self, text: &str) {
        self.section(text);
    }

    pub(crate) fn push_tile_widget(&self, id: String, root: &gtk::Box) {
        self.push_tile(id, root);
    }

    pub(crate) fn is_busy(&self, tag: &str) -> bool {
        self.busy.borrow().contains(tag)
    }

    pub(crate) fn is_lazy_armed(&self, id: &str) -> bool {
        self.lazy_armed.borrow().contains(id)
    }

    pub(crate) fn hide_drawer(self: &Rc<Self>) {
        self.hide();
    }

    pub(crate) fn flash_notice(&self, msg: &str, tone: Tone) {
        self.notice.flash(msg, tone, tone.lasts());
    }

    pub(crate) fn send_drive(self: &Rc<Self>, req: Request, tag: String) {
        self.busy.borrow_mut().insert(tag.clone());
        self.rendered.borrow_mut().clear();
        self.render();
        self.send(req, Some(tag));
    }

    pub(crate) fn drive_mount(self: &Rc<Self>, id: &str, read_only: bool) {
        self.send_drive(
            Request::DriveMount {
                id: id.into(),
                read_only,
            },
            format!("drv:{id}"),
        );
    }

    pub(crate) fn drive_eject(self: &Rc<Self>, id: &str, lazy: bool) {
        self.lazy_armed.borrow_mut().remove(id);
        self.send_drive(
            Request::DriveEject {
                id: Some(id.into()),
                lazy,
                quick: false,
            },
            format!("drv:{id}"),
        );
    }

    pub(crate) fn drive_lazy_eject_click(self: &Rc<Self>, id: &str) {
        let already = self.lazy_armed.borrow_mut().remove(id);
        if already {
            self.drive_eject(id, true);
            return;
        }
        self.lazy_armed.borrow_mut().insert(id.to_string());
        self.rendered.borrow_mut().clear();
        self.render();
    }

    pub(crate) fn drive_lock(self: &Rc<Self>, id: &str) {
        self.send_drive(Request::DriveLock { id: id.into() }, format!("drv:{id}"));
    }

    pub(crate) fn drive_ignore_held(self: &Rc<Self>, id: &str) {
        self.send_drive(
            Request::DriveIgnoreHeld { id: id.into() },
            format!("drv:{id}"),
        );
    }

    pub(crate) fn drive_refresh_handles(self: &Rc<Self>, id: &str) {
        self.send_drive(
            Request::DriveRefreshHandles { id: id.into() },
            format!("drv:{id}"),
        );
    }

    pub(crate) fn drive_prompt_unlock(self: &Rc<Self>, id: &str) {
        self.send(
            Request::DrivePromptUnlock { id: id.into() },
            Some(format!("drv:{id}")),
        );
    }

    pub(crate) fn while_locked_policy(&self) -> coupler_core::config::LockedPolicy {
        self.cfg.borrow().drives.while_locked
    }

    pub(crate) fn drive_unlock_broker(self: &Rc<Self>, id: &str) {
        self.send_drive(
            Request::DriveUnlock {
                id: id.into(),
                passphrase: None,
                use_broker: true,
            },
            format!("drv:{id}"),
        );
    }

    pub(crate) fn drive_unlock_passphrase(
        self: &Rc<Self>,
        id: &str,
        passphrase: coupler_core::drives::SecretString,
    ) {
        self.send_drive(
            Request::DriveUnlock {
                id: id.into(),
                passphrase: Some(passphrase),
                use_broker: false,
            },
            format!("drv:{id}"),
        );
    }

    pub(crate) fn cancel_unlock_prompt(self: &Rc<Self>) {
        // Close immediately on the client side so a dead daemon cannot trap
        // KeyboardMode::Exclusive focus behind the overlay.
        if let Some(old) = self.unlock_dlg.borrow_mut().take() {
            old.close();
        }
        self.send(Request::DriveCancelUnlock, Some("drv-cancel".into()));
    }

    pub(crate) fn open_mount_path(self: &Rc<Self>, mp: &str) {
        if self.shooting.get() {
            return;
        }
        let argv = self.cfg.borrow().drives.open_command.clone();
        let Some((prog, rest)) = argv.split_first() else {
            return;
        };
        if let Ok(mut child) = std::process::Command::new(prog)
            .args(rest)
            .arg(mp)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            self.hide();
        }
    }

    pub(crate) fn register_flush_label(&self, id: String, lbl: gtk::Label) {
        self.flush_labels.borrow_mut().insert(id, lbl);
    }

    fn update_flush_labels(&self, s: &Snapshot) {
        let labels = self.flush_labels.borrow();
        if labels.is_empty() {
            return;
        }
        for (id, lbl) in labels.iter() {
            if let Some(v) = s.volumes.iter().find(|v| v.id == *id) {
                lbl.set_text(&crate::drives_view::flush_detail(v));
            }
        }
    }

    fn build_drives(self: &Rc<Self>, s: &Snapshot) {
        widgets::clear(&self.list);
        self.tiles.borrow_mut().clear();
        self.flush_labels.borrow_mut().clear();
        crate::drives_view::build(self, s);
    }

    fn adapter_strip(self: &Rc<Self>, s: &Snapshot) {
        if let Some(a) = &s.adapter
            && a.state == AdapterState::FirmwareStuck
        {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 7);
            card.add_css_class("tile");
            card.add_css_class("stop");
            card.append(&label("UB500 dongle firmware stuck", &["name"]));
            let msg = label(
                a.detail
                    .as_deref()
                    .unwrap_or("USB 2357:0604 detected, but BlueZ reports no controller."),
                &["sub"],
            );
            msg.set_wrap(true);
            card.append(&msg);
            let well = gtk::Box::new(gtk::Orientation::Vertical, 2);
            well.add_css_class("well");
            well.add_css_class("error-well");
            if let Some(off) = a.onboard_disabled {
                let l = label(
                    &format!(
                        "Onboard MediaTek (13d3:3602): {}",
                        if off { "disabled" } else { "active!" }
                    ),
                    if off { &["go"] } else { &["caution"] },
                );
                well.append(&l);
            }
            if let Some(off) = a.autosuspend_off {
                let l = label(
                    &format!("btusb autosuspend: {}", if off { "off" } else { "on" }),
                    if off { &["go"] } else { &["caution"] },
                );
                well.append(&l);
            }
            card.append(&well);
            if a.can_reset_ub500 {
                let busy = self.busy.borrow().contains("reset");
                let btn = gtk::Button::with_label(if busy {
                    "Resetting UB500\u{2026}"
                } else {
                    "Reset UB500 Now"
                });
                btn.add_css_class("flat-chip");
                btn.set_sensitive(!busy);
                describe(&btn, "Run bt-dongle-watchdog.service to replug the UB500");
                let w = Rc::downgrade(self);
                btn.connect_clicked(move |_| {
                    if let Some(b) = w.upgrade() {
                        b.reset_adapter();
                    }
                });
                card.append(&btn);
            }
            self.list.append(&card);
            return;
        }
        if let Some(a) = &s.adapter
            && a.state == AdapterState::OnboardConflict
        {
            let strip = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            strip.add_css_class("strip");
            strip.add_css_class("caution");
            let l = label(
                a.detail
                    .as_deref()
                    .unwrap_or("Onboard MediaTek adapter active instead of UB500."),
                &["note-line", "caution"],
            );
            l.set_wrap(true);
            l.set_hexpand(true);
            strip.append(&l);
            self.list.append(&strip);
        }
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.add_css_class("well");
        row.add_css_class("health-strip");
        let (dot_class, text) = match (&s.adapter, s.bluetooth) {
            (Some(a), Some(true)) if a.state == AdapterState::Healthy => {
                let hci = a.hci.as_deref().unwrap_or("hci0");
                let label_text = if a.label == hci {
                    format!("{hci} \u{b7} up")
                } else {
                    format!("{} \u{b7} {hci} \u{b7} up", a.label)
                };
                ("", label_text)
            }
            (Some(a), _) if a.state == AdapterState::OnboardConflict => {
                ("caution", format!("{} \u{b7} conflict", a.label))
            }
            (_, Some(false)) => ("idle", "Bluetooth off".into()),
            (None, Some(true)) => ("", "Bluetooth \u{b7} up".into()),
            _ => ("stop", "No controller".into()),
        };
        let dot = label("\u{25cf}", &["health-dot"]);
        if !dot_class.is_empty() {
            dot.add_css_class(dot_class);
        }
        dot.set_valign(gtk::Align::Center);
        row.append(&dot);
        let txt = label(&text, &["health-text"]);
        txt.set_hexpand(true);
        txt.set_valign(gtk::Align::Center);
        txt.set_ellipsize(gtk::pango::EllipsizeMode::End);
        row.append(&txt);
        let pair_btn = gtk::Button::with_label("+ Pair device");
        pair_btn.add_css_class("pair-cta");
        pair_btn.set_valign(gtk::Align::Center);
        pair_btn.set_focus_on_click(false);
        pair_btn.set_sensitive(s.bluetooth == Some(true));
        describe(&pair_btn, "Open Pair tab to discover and pair a device (p)");
        let w = Rc::downgrade(self);
        pair_btn.connect_clicked(move |_| {
            if let Some(b) = w.upgrade() {
                b.set_view(View::Pair);
            }
        });
        row.append(&pair_btn);
        self.list.append(&row);
    }

    fn reset_adapter(self: &Rc<Self>) {
        if !self.busy.borrow_mut().insert("reset".into()) {
            return;
        }
        self.send(Request::ResetAdapter, Some("reset".into()));
        self.rendered.borrow_mut().clear();
        self.render();
    }

    fn force_central(self: &Rc<Self>) {
        if !self.busy.borrow_mut().insert("force_central".into()) {
            return;
        }
        self.send(Request::ForceCentral, Some("force_central".into()));
        self.rendered.borrow_mut().clear();
        self.render();
    }

    fn build_devices(self: &Rc<Self>, s: &Snapshot) {
        widgets::clear(&self.list);
        self.tiles.borrow_mut().clear();
        self.adapter_strip(s);
        let devices: Vec<&Device> = s
            .devices
            .iter()
            .filter(|d| d.kind != Kind::Lights)
            .collect();
        let has_phones = !s.phones.phones.is_empty() || s.phones.adb_mismatch.is_some();
        if devices.is_empty() && !has_phones {
            let text = match s.bluetooth {
                None => "Bluetooth is not running, and no batteries are in sight.",
                Some(false) => "Bluetooth is off. Pair or connect devices once it is on.",
                Some(true) => "No devices yet. Click + Pair device to pair one.",
            };
            self.list.append(&widgets::empty(text));
            return;
        }
        let now = coupler_core::now_ms();
        for w in &s.calls {
            let l = label(
                &format!(
                    "{}: {} left. Charge it before the call.",
                    w.words(now),
                    coupler_core::forecast::words(w.hours_left)
                ),
                &["note-line", "caution"],
            );
            l.set_wrap(true);
            self.list.append(&l);
        }
        let (on, off): (Vec<&Device>, Vec<&Device>) =
            devices.into_iter().partition(|d| d.connected);
        if !on.is_empty() {
            self.section("CONNECTED");
            for d in on {
                let t = self.device_tile(d, s, now);
                self.push_tile(d.id.clone(), &t);
            }
        }
        if !off.is_empty() {
            self.section("NOT CONNECTED");
            for d in off {
                let t = self.device_tile(d, s, now);
                self.push_tile(d.id.clone(), &t);
            }
        }
        if has_phones {
            self.section("PHONES");
            if let Some(m) = &s.phones.adb_mismatch {
                self.adb_mismatch_tile(m);
            }
            for p in &s.phones.phones {
                let t = self.phone_tile(p, &s.phones, &s.thresholds);
                self.push_tile(p.id.clone(), &t);
            }
        }
    }

    fn adb_mismatch_tile(self: &Rc<Self>, m: &coupler_core::phones::AdbMismatch) {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        root.add_css_class("tile");
        root.add_css_class("device");
        root.add_css_class("caution");
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        let title = label("adb server mismatch", &["name"]);
        text.append(&title);
        let run_name = std::path::Path::new(&m.running)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| m.running.clone());
        let sub = label(
            &format!(
                "port 5037 runs {run_name} ({}), not {}",
                m.running, m.expected
            ),
            &["sub"],
        );
        sub.set_wrap(true);
        sub.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        text.append(&sub);
        root.append(&text);
        let btn = gtk::Button::with_label("Restart SDK adb");
        btn.add_css_class("flat-chip");
        btn.set_valign(gtk::Align::Center);
        btn.set_focus_on_click(false);
        describe(
            &btn,
            "Restart port 5037 with the preferred Android SDK adb binary",
        );
        let w = Rc::downgrade(self);
        btn.connect_clicked(move |_| {
            if let Some(board) = w.upgrade() {
                board.send(Request::PhoneRestartAdb, None);
            }
        });
        root.append(&btn);
        self.list.append(&root);
    }

    fn phone_tile(
        self: &Rc<Self>,
        p: &coupler_core::phones::Phone,
        phones: &coupler_core::phones::PhonesState,
        t: &coupler_core::model::Thresholds,
    ) -> gtk::Box {
        use coupler_core::phones::PhoneState;
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("tile");
        root.add_css_class("device");
        match p.state {
            PhoneState::Missing => root.add_css_class("away"),
            PhoneState::Unauthorized | PhoneState::Offline => root.add_css_class("caution"),
            PhoneState::Ready | PhoneState::Other => {}
        }
        let level = match (p.state, p.battery_percent, p.charging) {
            (PhoneState::Ready, Some(_), Some(true)) => Level::Frost,
            (PhoneState::Ready, Some(b), _) if b <= t.red => Level::Red,
            (PhoneState::Ready, Some(b), _) if b <= t.amber => Level::Amber,
            (PhoneState::Unauthorized | PhoneState::Offline, _, _) => Level::Amber,
            _ => Level::Quiet,
        };
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let glyph = label("\u{f011c}", &["glyph"]);
        glyph.set_valign(gtk::Align::Center);
        top.append(&glyph);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        let name = label(&p.name, &["name"]);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.append(&name);

        let mut sub = vec![if p.state == PhoneState::Missing && p.wireless_hint {
            "unreachable".to_string()
        } else {
            p.state.as_str().to_string()
        }];
        let tr = p.transport.label();
        if !tr.is_empty() {
            sub.push(tr.to_string());
        }
        if let Some(ver) = &p.android_version {
            sub.push(format!("Android {ver}"));
        }
        if let Some(sc) = p.screen {
            sub.push(sc.label().to_string());
        }
        if p.charging == Some(true) {
            sub.push("charging".into());
        }
        if let Some(hint) = &p.action_needed {
            sub.push(hint.clone());
        }
        let sub_label = label(&sub.join(" \u{b7} "), &["sub"]);
        sub_label.set_wrap(true);
        sub_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        text.append(&sub_label);

        if let Some(lease) = &p.locked_by {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let badge = label(&format!("held: {}", lease.holder), &["badge"]);
            badge.set_ellipsize(gtk::pango::EllipsizeMode::End);
            row.append(&badge);
            text.append(&row);
        }
        top.append(&text);

        if let Some(pct) = p.battery_percent {
            let lbl = percent_label(pct, level);
            lbl.set_valign(gtk::Align::Center);
            top.append(&lbl);
        }
        if p.locked_by.is_some() {
            let unlock = gtk::Button::with_label("Unlock");
            unlock.add_css_class("flat-chip");
            unlock.set_valign(gtk::Align::Center);
            unlock.set_focus_on_click(false);
            describe(&unlock, &format!("Force-release lease on {}", p.name));
            let (w, id) = (Rc::downgrade(self), p.id.clone());
            unlock.connect_clicked(move |_| {
                if let Some(board) = w.upgrade() {
                    board.send(
                        Request::PhoneRelease {
                            target: id.clone(),
                            holder: None,
                            token: None,
                            force: true,
                        },
                        None,
                    );
                }
            });
            top.append(&unlock);
        }
        if p.reachable && phones.scrcpy_available {
            let mirror = gtk::Button::with_label("Mirror");
            mirror.add_css_class("flat-chip");
            mirror.set_valign(gtk::Align::Center);
            mirror.set_focus_on_click(false);
            describe(&mirror, &format!("Open scrcpy mirror for {}", p.name));
            let (w, id) = (Rc::downgrade(self), p.id.clone());
            mirror.connect_clicked(move |_| {
                if let Some(board) = w.upgrade() {
                    board.send(
                        Request::PhoneMirror {
                            target: Some(id.clone()),
                            session: coupler_core::protocol::Session::current(),
                        },
                        Some("phone_mirror".into()),
                    );
                }
            });
            top.append(&mirror);
        }
        root.append(&top);
        if let Some(pct) = p.battery_percent {
            root.append(&battery_meter(pct, level));
        }
        root
    }

    fn device_tile(self: &Rc<Self>, d: &Device, s: &Snapshot, now: u64) -> gtk::Box {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("tile");
        root.add_css_class("device");
        let level = d.level(&s.thresholds);
        apply_level_class(&root, level);
        if !d.connected {
            root.add_css_class("away");
        }
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let glyph = label(d.kind.glyph(), &["glyph"]);
        glyph.set_valign(gtk::Align::Center);
        top.append(&glyph);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        let name = label(&d.name, &["name"]);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.append(&name);
        let mut sub = vec![since(d, now)];
        let v = via(d);
        if !v.is_empty() {
            sub.push(v.to_string());
        }
        if d.charging == Some(true) {
            sub.push("charging".into());
        }
        if d.bt_connected == Some(true) {
            sub.push("Bluetooth on".into());
        }
        if let Some(w) = d.wear_percent {
            sub.push(format!("battery wearing: drains {w}% faster"));
        }
        if let Some(left) = d.left_words() {
            sub.push(left);
            // A date is worth reading within a fortnight.
            if let Some(by) = d.charge_by(&s.thresholds, now)
                && by < now + 14 * 86_400_000
            {
                sub.push(format!("charge by {}", coupler_core::time::ahead(now, by)));
            }
        }
        let sub_label = label(&sub.join(" \u{b7} "), &["sub"]);
        sub_label.set_wrap(true);
        sub_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        text.append(&sub_label);
        // Keep healthy tiles uncluttered; surface role only when a classic link
        // flipped to PERIPHERAL (causes A2DP stutter on the UB500).
        if (d.connected || d.bt_connected == Some(true))
            && d.transport == Some(LinkTransport::Classic)
            && d.link_role == Some(LinkRole::Peripheral)
        {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            row.append(&label("PERIPHERAL", &["badge", "periph"]));
            text.append(&row);
        }
        top.append(&text);
        if d.address.is_some() {
            text.set_cursor_from_name(Some("pointer"));
            let click = gtk::GestureClick::new();
            let (w, id) = (Rc::downgrade(self), d.id.clone());
            click.connect_released(move |_, _, _, _| {
                if let Some(board) = w.upgrade() {
                    board.open_detail(id.clone());
                }
            });
            text.add_controller(click);
        }
        if let Some(p) = d.battery_percent {
            let pct = percent_label(p, level);
            pct.set_valign(gtk::Align::Center);
            top.append(&pct);
        }
        if d.address.is_some() {
            let busy = self.busy.borrow().contains(&d.id);
            // The headset's button works its Bluetooth side.
            let linked = d.bt_connected.unwrap_or(d.connected);
            let text = match (busy, linked) {
                (true, false) => "Connecting\u{2026}",
                (true, true) => "Disconnecting\u{2026}",
                (false, true) => "Disconnect",
                (false, false) => "Connect",
            };
            let b = gtk::Button::with_label(text);
            b.add_css_class("flat-chip");
            b.set_valign(gtk::Align::Center);
            b.set_focus_on_click(false);
            b.set_sensitive(!busy && s.bluetooth == Some(true));
            describe(&b, &format!("{text} {} (\u{23ce})", d.name));
            let (w, id, on) = (Rc::downgrade(self), d.id.clone(), !linked);
            b.connect_clicked(move |_| {
                if let Some(board) = w.upgrade() {
                    board.connect_device(&id, on);
                }
            });
            top.append(&b);
        }
        root.append(&top);
        if let Some(p) = d.battery_percent {
            root.append(&battery_meter(p, level));
        }
        if let Some(t) = d.tuning.filter(|_| d.connected) {
            self.headset_controls(&root, t);
        }
        root
    }

    /// The headset's sidetone slider and EQ presets. It cannot say what it
    /// is set to: they show what Coupler last set.
    fn headset_controls(self: &Rc<Self>, tile: &gtk::Box, t: Tuning) {
        let picked = self.headset.get();
        let row = |name: &str| {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let l = label(name, &["sub"]);
            l.set_width_chars(8);
            l.set_xalign(0.0);
            row.append(&l);
            tile.append(&row);
            row
        };

        let side = row("Sidetone");
        let level = picked.sidetone.or(t.sidetone);
        let words = |v: u8| format!("{v} \u{b7} {}", headset::sidetone_step(v));
        let scale = kit::slider(0.0, headset::SIDETONE_MAX as f64, level.unwrap_or(0) as f64);
        scale.set_hexpand(true);
        scale.set_valign(gtk::Align::Center);
        describe(&scale, "How much of your own voice you hear");
        // The wheel scrolls the list past the slider, not the sidetone.
        for c in scale.observe_controllers().snapshot() {
            if let Ok(c) = c.downcast::<gtk::EventControllerScroll>() {
                scale.remove_controller(&c);
            }
        }
        let value = label(
            &level.map_or("not set".into(), words),
            &["sub", "headset-value"],
        );
        value.set_width_chars(12);
        value.set_xalign(1.0);
        let (w, shown) = (Rc::downgrade(self), value.clone());
        scale.connect_value_changed(move |sc| {
            let v = sc.value().round() as u8;
            shown.set_text(&words(v));
            if let Some(b) = w.upgrade() {
                b.sidetone_moved(v);
            }
        });
        side.append(&scale);
        side.append(&value);

        let eq = row("EQ");
        let items: Vec<(Option<u8>, &str)> = headset::EQ_PRESETS
            .iter()
            .zip(0u8..)
            .map(|((_, name), slot)| (Some(slot), *name))
            .collect();
        let w = Rc::downgrade(self);
        let seg = kit::segmented(&items, picked.eq.or(t.eq), move |slot| {
            if let (Some(b), Some(slot)) = (w.upgrade(), slot) {
                b.headset.set(Tuning {
                    eq: Some(slot),
                    ..b.headset.get()
                });
                let seq = b.eq_gen.get() + 1;
                b.eq_gen.set(seq);
                b.send(
                    Request::Headset {
                        action: HeadsetAction::Eq(slot),
                    },
                    Some(format!("eq:{seq}")),
                );
            }
        });
        eq.append(&seg);
    }

    /// The sidetone slider moved: send where it stops.
    fn sidetone_moved(self: &Rc<Self>, v: u8) {
        self.headset.set(Tuning {
            sidetone: Some(v),
            ..self.headset.get()
        });
        self.tuning_until.set(Some(
            std::time::Instant::now() + std::time::Duration::from_secs(3),
        ));
        let seq = self.sidetone_gen.get() + 1;
        self.sidetone_gen.set(seq);
        let w = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
            if let Some(b) = w.upgrade()
                && b.sidetone_gen.get() == seq
            {
                b.send(
                    Request::Headset {
                        action: HeadsetAction::Sidetone(v),
                    },
                    Some(format!("sidetone:{seq}")),
                );
            }
        });
    }

    fn connect_device(self: &Rc<Self>, id: &str, on: bool) {
        if !self.busy.borrow_mut().insert(id.to_string()) {
            return;
        }
        let req = if on {
            Request::Connect { id: id.into() }
        } else {
            Request::Disconnect { id: id.into() }
        };
        self.send(req, Some(id.to_string()));
        self.rendered.borrow_mut().clear();
        self.render();
    }

    fn light_action(self: &Rc<Self>, action: LightAction) {
        if self.lights_busy.replace(true) {
            return;
        }
        // A preset or the switch: the sliders follow the lights again.
        *self.tune.borrow_mut() = None;
        self.tuning_until.set(None);
        self.send(Request::Light { action }, None);
        self.rendered.borrow_mut().clear();
        self.render();
    }

    /// Lights changed outside Coupler (the Elgato app): keep what they are
    /// now as the preset, or put the preset back.
    fn drift_tile(self: &Rc<Self>, preset: &str, drift: &[coupler_core::model::Drift]) {
        let busy = self.lights_busy.get();
        let tile = gtk::Box::new(gtk::Orientation::Vertical, 8);
        tile.add_css_class("tile");
        tile.add_css_class("drift");
        tile.add_css_class("caution");
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.append(&label("Changed outside Coupler", &["name"]));
        let what: Vec<String> = drift
            .iter()
            .map(|d| {
                format!(
                    "{} {}% {}K",
                    d.name,
                    d.state.brightness,
                    coupler_core::config::kelvin(d.state.mireds)
                )
            })
            .collect();
        let sub = label(&format!("{}, not {preset}", what.join(", ")), &["sub"]);
        sub.set_wrap(true);
        text.append(&sub);
        tile.append(&text);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let n = drift.len();
        let save = gtk::Button::with_label(&format!(
            "Save {} to {preset}",
            if n == 1 {
                "it".to_string()
            } else {
                n.to_string()
            }
        ));
        save.add_css_class("flat-chip");
        save.set_sensitive(!busy);
        describe(
            &save,
            &format!("Write these levels into the {preset} preset in config.toml"),
        );
        let lights: Vec<(String, coupler_core::model::LightState)> =
            drift.iter().map(|d| (d.light.clone(), d.state)).collect();
        let (w, name) = (Rc::downgrade(self), preset.to_string());
        save.connect_clicked(move |_| {
            if let Some(board) = w.upgrade() {
                let p = coupler_core::elgato::preset_from(&board.cfg.borrow(), &name, &lights);
                board.save_preset(p);
            }
        });
        row.append(&save);
        let back = gtk::Button::with_label(&format!(
            "Put {} back",
            if n == 1 {
                "it".to_string()
            } else {
                n.to_string()
            }
        ));
        back.add_css_class("flat-chip");
        back.set_sensitive(!busy);
        describe(&back, &format!("Set the lights to {preset} again (Enter)"));
        let (w, name) = (Rc::downgrade(self), preset.to_string());
        back.connect_clicked(move |_| {
            if let Some(board) = w.upgrade() {
                board.light_action(LightAction::Preset(name.clone()));
            }
        });
        row.append(&back);
        tile.append(&row);
        self.push_tile(format!("preset:{preset}"), &tile);
    }

    /// The levels the sliders start from: the lit lights, else the preset
    /// they were last set to (or the default).
    fn tune_start(&self, s: &Snapshot) -> Preset {
        if let Some(t) = self.tune.borrow().clone() {
            return t;
        }
        let cfg = self.cfg.borrow();
        let base = s
            .lights
            .applied
            .as_deref()
            .or(s.lights.default_preset.as_deref())
            .and_then(|n| cfg.preset(n))
            .cloned()
            .unwrap_or_default();
        let mut p = Preset {
            name: base.name.clone(),
            mireds: base.mireds.or(Some(312)),
            ..Default::default()
        };
        for l in &cfg.light {
            let st = s
                .device(&format!("light:{}", l.name))
                .and_then(|d| d.light)
                .filter(|st| st.on);
            let level = st
                .map(|st| st.brightness)
                .or_else(|| base.level(l.role.as_deref()))
                .unwrap_or(20);
            *slot(&mut p, l.role.as_deref()) = Some(level.clamp(1, 100));
            if let Some(st) = st {
                p.mireds = Some(st.mireds.clamp(143, 344));
            }
        }
        p
    }

    /// Sliders for each role's level and the temperature, the key to fill
    /// ratio as you drag, and Save as preset.
    fn build_tune(self: &Rc<Self>, s: &Snapshot) {
        let cfg = self.cfg.borrow().clone();
        let start = self.tune_start(s);
        self.section("TUNE");
        let tile = gtk::Box::new(gtk::Orientation::Vertical, 6);
        tile.add_css_class("tile");
        tile.add_css_class("tune");
        let summary = label("", &["sub", "tune-summary"]);
        summary.set_wrap(true);
        let warn = label("", &["note-line", "caution"]);
        warn.set_wrap(true);
        let show = {
            let (summary, warn, cfg) = (summary.clone(), warn.clone(), cfg.clone());
            move |p: &Preset| {
                let mut parts = vec![];
                for (role, v) in [
                    ("key", p.key),
                    ("fill", p.fill),
                    ("back", p.back),
                    ("level", p.brightness),
                ] {
                    if let Some(v) = v {
                        parts.push(format!("{role} {v}"));
                    }
                }
                if let (Some(k), Some(f)) = (p.key, p.fill)
                    && let Some(r) = coupler_core::config::ratio(k, f)
                {
                    parts.push(format!("{r} key to fill"));
                }
                let m = p.mireds.unwrap_or(312);
                parts.push(format!("{}K", kelvin(m)));
                summary.set_text(&parts.join(" \u{b7} "));
                match coupler_core::config::near_bad(&cfg.lights, m) {
                    Some(b) => {
                        warn.set_text(&format!(
                            "Near {}K ({b} mireds), marked as bad in config.toml",
                            kelvin(b)
                        ));
                        warn.set_visible(true);
                    }
                    None => warn.set_visible(false),
                }
            }
        };
        show(&start);
        let mut roles: Vec<Option<String>> = vec![];
        for l in &cfg.light {
            if !roles.contains(&l.role) {
                roles.push(l.role.clone());
            }
        }
        let mut sliders: Vec<(String, gtk::Scale, u16, u16)> = vec![];
        for role in &roles {
            let mut probe = start.clone();
            let v = slot(&mut probe, role.as_deref()).unwrap_or(20);
            let name = role.clone().unwrap_or_else(|| "level".into());
            sliders.push((
                name,
                gtk::Scale::with_range(gtk::Orientation::Horizontal, 1.0, 100.0, 1.0),
                v as u16,
                0,
            ));
        }
        sliders.push((
            "temp".into(),
            gtk::Scale::with_range(gtk::Orientation::Horizontal, 143.0, 344.0, 1.0),
            start.mireds.unwrap_or(312),
            1,
        ));
        let show = Rc::new(show);
        for (name, scale, v, _) in &sliders {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let l = label(name, &["sub", "tune-label"]);
            l.set_width_chars(5);
            l.set_xalign(0.0);
            row.append(&l);
            scale.set_value(*v as f64);
            scale.set_hexpand(true);
            scale.set_draw_value(false);
            scale.add_css_class("tune-scale");
            describe(scale, &format!("{name} (drag; the lights follow)"));
            let (w, role, show) = (Rc::downgrade(self), name.clone(), show.clone());
            scale.connect_value_changed(move |sc| {
                let Some(b) = w.upgrade() else {
                    return;
                };
                let v = sc.value().round();
                let mut t = b.tune.borrow().clone().unwrap_or_else(|| {
                    b.snap
                        .borrow()
                        .as_ref()
                        .map(|s| b.tune_start(s))
                        .unwrap_or_default()
                });
                match role.as_str() {
                    "temp" => t.mireds = Some(v as u16),
                    "level" => t.brightness = Some(v as u8),
                    r => *slot(&mut t, Some(r)) = Some(v as u8),
                }
                show(&t);
                *b.tune.borrow_mut() = Some(t);
                b.tuning_until.set(Some(
                    std::time::Instant::now() + std::time::Duration::from_secs(3),
                ));
                let seq = b.tune_gen.get() + 1;
                b.tune_gen.set(seq);
                let w = Rc::downgrade(&b);
                glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
                    if let Some(b) = w.upgrade()
                        && b.tune_gen.get() == seq
                        && let Some(t) = b.tune.borrow().clone()
                    {
                        b.send(
                            Request::Light {
                                action: LightAction::Custom(Preset {
                                    name: String::new(),
                                    ..t
                                }),
                            },
                            Some("tune".into()),
                        );
                    }
                });
            });
            row.append(scale);
            tile.append(&row);
        }
        tile.append(&summary);
        tile.append(&warn);
        let save = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some("preset name"));
        entry.set_text(if start.name.is_empty() {
            "custom"
        } else {
            &start.name
        });
        save.append(&entry);
        let b = gtk::Button::with_label("Save as preset");
        b.add_css_class("flat-chip");
        describe(&b, "Write these levels into config.toml as a preset");
        let w = Rc::downgrade(self);
        b.connect_clicked(move |_| {
            if let Some(board) = w.upgrade() {
                let name = entry.text().trim().to_string();
                if name.is_empty() {
                    board
                        .notice
                        .flash("Name the preset first", Tone::Error, Tone::Error.lasts());
                    return;
                }
                let t = board.tune.borrow().clone().unwrap_or_else(|| {
                    board
                        .snap
                        .borrow()
                        .as_ref()
                        .map(|s| board.tune_start(s))
                        .unwrap_or_default()
                });
                board.save_preset(Preset { name, ..t });
            }
        });
        save.append(&b);
        tile.append(&save);
        self.list.append(&tile);
    }

    fn save_preset(self: &Rc<Self>, preset: coupler_core::config::Preset) {
        if self.lights_busy.replace(true) {
            return;
        }
        self.tuning_until.set(None);
        self.send(Request::SavePreset { preset }, Some("save".into()));
        self.rendered.borrow_mut().clear();
        self.render();
    }

    /// Inline radio/bond diagnostics card for one Bluetooth device.
    /// Keeps audio routing strictly in Points.
    fn build_detail(self: &Rc<Self>, d: &Device, s: &Snapshot) {
        widgets::clear(&self.list);
        self.tiles.borrow_mut().clear();
        let now = coupler_core::now_ms();
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let back = gtk::Button::with_label("\u{2190} Devices");
        back.add_css_class("flat-chip");
        back.set_focus_on_click(false);
        let w = Rc::downgrade(self);
        back.connect_clicked(move |_| {
            if let Some(b) = w.upgrade() {
                b.close_detail();
            }
        });
        head.append(&back);
        let title = label(&d.name, &["detail-title"]);
        title.set_hexpand(true);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        head.append(&title);
        if let Some(trusted) = d.trusted {
            let b = label(
                if trusted { "Trusted" } else { "Untrusted" },
                if trusted {
                    &["badge", "go"]
                } else {
                    &["badge"]
                },
            );
            b.set_valign(gtk::Align::Center);
            head.append(&b);
        }
        self.list.append(&head);

        if let Some(addr) = &d.address {
            let id_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let mut text = addr.clone();
            if d.via == Via::BaseStation {
                text.push_str(" \u{b7} base station");
            }
            let mac = label(&text, &["detail-mac"]);
            mac.set_hexpand(true);
            id_row.append(&mac);
            let copy = gtk::Button::with_label("Copy");
            copy.add_css_class("escape-link");
            copy.set_focus_on_click(false);
            let addr_copy = addr.clone();
            let w = Rc::downgrade(self);
            copy.connect_clicked(move |_| {
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(&addr_copy);
                }
                if let Some(b) = w.upgrade() {
                    b.notice
                        .flash("Copied MAC address", Tone::Info, Tone::Info.lasts());
                }
            });
            id_row.append(&copy);
            self.list.append(&id_row);
        }

        if let Some(p) = d.battery_percent {
            let tile = gtk::Box::new(gtk::Orientation::Vertical, 6);
            tile.add_css_class("tile");
            tile.add_css_class("device");
            let level = d.level(&s.thresholds);
            apply_level_class(&tile, level);
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let lbl = label("BATTERY & FORECAST", &["metric-key"]);
            lbl.set_hexpand(true);
            top.append(&lbl);
            top.append(&percent_label(p, level));
            tile.append(&top);
            tile.append(&battery_meter(p, level));
            let mut parts = vec![];
            if d.charging == Some(true) {
                parts.push("charging".into());
            }
            if let Some(left) = d.left_words() {
                parts.push(left);
                if let Some(by) = d.charge_by(&s.thresholds, now)
                    && by < now + 14 * 86_400_000
                {
                    parts.push(format!("charge by {}", coupler_core::time::ahead(now, by)));
                }
            }
            if let Some(w) = d.wear_percent {
                parts.push(format!("wear: +{w}% drain"));
            }
            if !parts.is_empty() {
                tile.append(&label(&parts.join(" \u{b7} "), &["sub"]));
            }
            self.list.append(&tile);
        }

        // Pure radio / BlueZ diagnostics grid (no Points route, no audio codec).
        let diag = gtk::Box::new(gtk::Orientation::Vertical, 6);
        diag.add_css_class("tile");
        diag.append(&label("LINK & RADIO DIAGNOSTICS", &["metric-key"]));
        let grid = gtk::Grid::new();
        grid.set_column_spacing(6);
        grid.set_row_spacing(6);
        grid.set_column_homogeneous(true);

        let cell = |k: &str, v: &str, v_class: Option<&str>, sub: &str| {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
            b.add_css_class("metrics-cell");
            b.append(&label(k, &["metric-key"]));
            let vl = match v_class {
                Some(c) => label(v, &["metric-val", c]),
                None => label(v, &["metric-val"]),
            };
            b.append(&vl);
            b.append(&label(sub, &["metric-sub"]));
            b
        };
        let bt_on = d.bt_connected.unwrap_or(d.connected);
        let (role_val, role_cls, role_sub) = match (bt_on, d.link_role) {
            (true, Some(LinkRole::Central)) => ("CENTRAL", Some("go"), "host controls link"),
            (true, Some(LinkRole::Peripheral)) => {
                ("PERIPHERAL", Some("caution"), "may stutter Classic")
            }
            (true, None) => ("linked", None, "role unavailable"),
            (false, _) => ("offline", Some("dim"), "not connected"),
        };
        let role_cell = cell("LINK ROLE", role_val, role_cls, role_sub);
        if bt_on
            && d.transport == Some(LinkTransport::Classic)
            && d.link_role == Some(LinkRole::Peripheral)
            && s.adapter.as_ref().is_some_and(|a| a.can_force_central)
        {
            let fc = gtk::Button::with_label("Force Central");
            fc.add_css_class("flat-chip");
            fc.set_focus_on_click(false);
            let w = Rc::downgrade(self);
            fc.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.force_central();
                }
            });
            role_cell.append(&fc);
        }
        grid.attach(&role_cell, 0, 0, 1, 1);

        let (tr_val, tr_sub) = match (d.transport, d.via) {
            (Some(t), Via::BaseStation) => (t.label(), "2.4 GHz base + BT"),
            (Some(LinkTransport::Classic), _) => ("Classic", "BR/EDR link"),
            (Some(LinkTransport::Le), _) => ("LE", "Bluetooth Low Energy"),
            (Some(LinkTransport::Unknown), _) | (None, _) => ("Unknown", "BlueZ default"),
        };
        grid.attach(&cell("TRANSPORT", tr_val, None, tr_sub), 1, 0, 1, 1);

        let (sig_val, sig_sub) = match (bt_on, d.rssi) {
            (true, Some(r)) => (format!("{r} dBm"), signal_quality(r)),
            (true, None) => ("active".into(), "RSSI not reported"),
            (false, _) => ("offline".into(), "not connected"),
        };
        grid.attach(&cell("SIGNAL", &sig_val, None, sig_sub), 0, 1, 1, 1);

        let cap_text = if d.capabilities.is_empty() {
            "none".into()
        } else {
            d.capabilities.join(" \u{b7} ")
        };
        grid.attach(
            &cell(
                "PROFILES (BLUEZ)",
                &cap_text,
                Some("frost"),
                "advertised UUIDs",
            ),
            1,
            1,
            1,
            1,
        );
        diag.append(&grid);
        self.list.append(&diag);

        if d.address.is_some() {
            let ctrls = gtk::Grid::new();
            ctrls.set_column_spacing(6);
            ctrls.set_row_spacing(6);
            ctrls.set_column_homogeneous(true);

            let busy = self.busy.borrow().contains(&d.id);
            let conn_btn = gtk::Button::with_label(match (busy, bt_on) {
                (true, false) => "Connecting\u{2026}",
                (true, true) => "Disconnecting\u{2026}",
                (false, true) => "Disconnect BT",
                (false, false) => "Connect BT",
            });
            conn_btn.add_css_class("flat-chip");
            conn_btn.set_focus_on_click(false);
            conn_btn.set_sensitive(!busy && s.bluetooth == Some(true));
            let (w, id, on) = (Rc::downgrade(self), d.id.clone(), !bt_on);
            conn_btn.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.connect_device(&id, on);
                }
            });
            ctrls.attach(&conn_btn, 0, 0, 1, 1);

            let trusted = d.trusted.unwrap_or(false);
            let trust_btn =
                gtk::Button::with_label(if trusted { "Trust: ON" } else { "Trust: OFF" });
            trust_btn.add_css_class("flat-chip");
            trust_btn.set_focus_on_click(false);
            trust_btn.set_sensitive(!self.busy.borrow().contains("trust"));
            let (w, id) = (Rc::downgrade(self), d.id.clone());
            trust_btn.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.set_trusted(&id, !trusted);
                }
            });
            ctrls.attach(&trust_btn, 1, 0, 1, 1);

            let repair_busy = self.busy.borrow().contains("repair") || s.pairing.busy.is_some();
            let repair_btn = gtk::Button::with_label(if repair_busy {
                "Re-pairing\u{2026}"
            } else {
                "Re-pair"
            });
            repair_btn.add_css_class("flat-chip");
            repair_btn.set_focus_on_click(false);
            repair_btn.set_sensitive(!repair_busy && s.bluetooth == Some(true));
            let (w, id) = (Rc::downgrade(self), d.id.clone());
            repair_btn.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.re_pair(&id);
                }
            });
            ctrls.attach(&repair_btn, 0, 1, 1, 1);

            let forget = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .accessible_role(gtk::AccessibleRole::Button)
                .build();
            forget.add_css_class("hold-btn");
            let fl = label("Hold to Forget", &[]);
            fl.set_halign(gtk::Align::Center);
            forget.append(&fl);
            let bar = widgets::hold_bar();
            bar.set_visible(true);
            *self.forget_bar.borrow_mut() = Some(bar.clone());
            forget.append(&bar);
            let press = gtk::GestureClick::new();
            press.set_button(1);
            let (w, id, bar2) = (Rc::downgrade(self), d.id.clone(), bar.clone());
            press.connect_pressed(move |_, _, _, _| {
                if let Some(b) = w.upgrade() {
                    b.start_hold(id.clone(), None, bar2.clone());
                }
            });
            let w = Rc::downgrade(self);
            press.connect_released(move |_, _, _, _| {
                if let Some(b) = w.upgrade() {
                    b.cancel_hold();
                }
            });
            let w = Rc::downgrade(self);
            press.connect_cancel(move |_, _| {
                if let Some(b) = w.upgrade() {
                    b.cancel_hold();
                }
            });
            forget.add_controller(press);
            ctrls.attach(&forget, 1, 1, 1, 1);
            self.list.append(&ctrls);
        }

        let log = self.detail_log.borrow();
        if !log.is_empty() {
            self.section("RECENT HISTORY");
            let well = gtk::Box::new(gtk::Orientation::Vertical, 4);
            well.add_css_class("well");
            well.add_css_class("hist-box");
            for e in log.iter() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                row.add_css_class("hist-row");
                let when = label(&coupler_core::time::stamp(now, e.at), &["dim", "time"]);
                when.set_width_chars(15);
                row.append(&when);
                let what = label(
                    &e.what,
                    if e.what == "connected" {
                        &["go"]
                    } else {
                        &["dim"]
                    },
                );
                row.append(&what);
                well.append(&row);
            }
            self.list.append(&well);
        }
    }

    fn set_trusted(self: &Rc<Self>, id: &str, trusted: bool) {
        if !self.busy.borrow_mut().insert("trust".into()) {
            return;
        }
        self.send(
            Request::SetTrusted {
                id: id.to_string(),
                trusted,
            },
            Some("trust".into()),
        );
        self.rendered.borrow_mut().clear();
        self.render();
    }

    fn re_pair(self: &Rc<Self>, id: &str) {
        if !self.busy.borrow_mut().insert("repair".into()) {
            return;
        }
        self.send(
            Request::RePair {
                id: id.to_string(),
                auto_trust: self.auto_trust.get(),
            },
            Some("repair".into()),
        );
        self.set_view_inner(View::Pair, false);
    }

    fn answer(self: &Rc<Self>, accept: bool) {
        self.send(Request::Confirm { accept }, Some("confirm".into()));
    }

    fn submit_pin(self: &Rc<Self>, value: Option<String>) {
        self.send(Request::SubmitPin { value }, Some("pin".into()));
    }

    fn cancel_pair(self: &Rc<Self>) {
        self.send(Request::CancelPair, Some("cancel_pair".into()));
    }

    fn pair_device(self: &Rc<Self>, address: &str) {
        if self.busy.borrow().contains("pair") {
            return;
        }
        self.busy.borrow_mut().insert("pair".into());
        self.send(
            Request::Pair {
                address: address.to_string(),
                auto_trust: self.auto_trust.get(),
            },
            Some("pair".into()),
        );
        self.rendered.borrow_mut().clear();
        self.render();
    }

    fn open_external(self: &Rc<Self>, tool: &str) {
        let argv = match tool {
            "blueman" => vec!["blueman-manager".to_string()],
            "bluetoothctl" => {
                let set = self.cfg.borrow().drawer.terminal.clone();
                match terminal(&set) {
                    Some(t) => in_terminal(&t, "bluetoothctl"),
                    None => {
                        self.notice.flash(
                            "No terminal found: set [drawer] terminal",
                            Tone::Error,
                            Tone::Error.lasts(),
                        );
                        return;
                    }
                }
            }
            _ => return,
        };
        let needs = if tool == "blueman" {
            "blueman-manager"
        } else {
            "bluetoothctl"
        };
        if !self.shooting.get()
            && let Some(missing) = [argv[0].as_str(), needs].into_iter().find(|b| !on_path(b))
        {
            self.notice.flash(
                &format!("{missing} is not installed"),
                Tone::Error,
                Tone::Error.lasts(),
            );
            return;
        }
        self.hide();
        if self.shooting.get() {
            return;
        }
        let mut cmd = std::process::Command::new("systemd-run");
        cmd.args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--slice=app.slice",
            "--",
        ])
        .args(&argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
        let spawned = cmd.spawn().or_else(|_| {
            std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        });
        if let Ok(mut child) = spawned {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    fn escape_hatch(self: &Rc<Self>, caption: &str) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.add_css_class("escape-row");
        let cap = label(caption, &["dim"]);
        cap.set_hexpand(true);
        cap.set_wrap(true);
        row.append(&cap);
        for (text, key) in [
            ("blueman-manager \u{2197}", "blueman"),
            ("bluetoothctl \u{2197}", "bluetoothctl"),
        ] {
            let b = gtk::Button::with_label(text);
            b.add_css_class("escape-link");
            b.set_focus_on_click(false);
            let w = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                if let Some(board) = w.upgrade() {
                    board.open_external(key);
                }
            });
            row.append(&b);
        }
        row
    }

    fn nearby_row(self: &Rc<Self>, n: &Nearby, busy: Option<&str>, unnamed: bool) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.add_css_class(if unnamed { "unnamed-row" } else { "tile" });
        if !unnamed {
            row.add_css_class("device");
            let glyph = label(n.kind.glyph(), &["glyph"]);
            glyph.set_valign(gtk::Align::Center);
            row.append(&glyph);
        }
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        let name = label(
            if unnamed { &n.address } else { &n.name },
            if unnamed { &["unnamed-mac"] } else { &["name"] },
        );
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.append(&name);
        let mut sub = vec![];
        if unnamed {
            sub.push(n.vendor.as_deref().unwrap_or("Unknown BLE").to_string());
        } else {
            sub.push(n.kind.as_str().to_string());
            if let Some(t) = n.transport {
                sub.push(t.label().to_string());
            }
        }
        if let Some(r) = n.rssi {
            sub.push(format!("{r} dBm"));
        }
        text.append(&label(
            &sub.join(" \u{b7} "),
            if unnamed { &["unnamed-meta"] } else { &["sub"] },
        ));
        row.append(&text);
        if let Some(r) = n.rssi {
            let bars = label(rssi_bars(r), &["signal"]);
            if r < -78 {
                bars.add_css_class("dim");
            } else if r < -66 {
                bars.add_css_class("weak");
            }
            bars.set_valign(gtk::Align::Center);
            row.append(&bars);
        }
        let this = busy == Some(n.address.as_str());
        let b = gtk::Button::with_label(if this { "Pairing\u{2026}" } else { "Pair" });
        b.add_css_class("flat-chip");
        b.set_valign(gtk::Align::Center);
        b.set_focus_on_click(false);
        b.set_sensitive(busy.is_none());
        describe(&b, &format!("Pair and connect {} (\u{23ce})", n.name));
        let (w, a) = (Rc::downgrade(self), n.address.clone());
        b.connect_clicked(move |_| {
            if let Some(board) = w.upgrade() {
                board.pair_device(&a);
            }
        });
        row.append(&b);
        row
    }

    /// Nearby devices to pair, active Agent1 flows, failures, and escape hatch.
    fn build_pair(self: &Rc<Self>, s: &Snapshot) {
        let p = &s.pairing;
        // Preserve the live PIN entry and its focus/cursor across snapshot rebuilds.
        let preserved_pin = p.pin.as_ref().and_then(|pin| {
            let key = (pin.address.clone(), pin.numeric_only);
            let saved = self.pin_entry.borrow();
            let (k, existing) = saved.as_ref()?;
            if *k != key {
                return None;
            }
            let win_focus = gtk::prelude::GtkWindowExt::focus(self.drawer.window());
            let had_focus = existing.has_focus()
                || win_focus
                    .as_ref()
                    .is_some_and(|f| f == existing || f.is_ancestor(existing));
            let cursor = existing.position();
            let sel = existing.selection_bounds();
            let e = existing.clone();
            drop(saved);
            if let Some(parent) = e.parent().and_downcast::<gtk::Box>() {
                parent.remove(&e);
            }
            Some((e, had_focus, cursor, sel))
        });
        widgets::clear(&self.list);
        self.tiles.borrow_mut().clear();
        if s.bluetooth != Some(true) {
            self.adapter_strip(s);
            self.list.append(&widgets::empty(
                "Bluetooth is off or unavailable. Turn it on or reset the adapter to pair.",
            ));
            self.list.append(&self.escape_hatch("Need manual tools?"));
            return;
        }
        let now = coupler_core::now_ms();

        // Scan control bar.
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar.add_css_class("well");
        bar.add_css_class("scan-bar");
        let dot = label("\u{25cf}", &["scan-dot"]);
        if !p.discovering {
            dot.add_css_class("idle");
        }
        bar.append(&dot);
        let scan_words = if p.discovering {
            if let Some(until) = p.discover_until_ms {
                let left = until.saturating_sub(now) / 1000;
                format!("Scanning \u{b7} {}:{:02}", left / 60, left % 60)
            } else {
                "Scanning\u{2026}".into()
            }
        } else if p.busy.is_some() {
            "Scan paused while pairing".into()
        } else {
            "Scan paused".into()
        };
        let scan_lbl = label(&scan_words, &["scan-text"]);
        scan_lbl.set_hexpand(true);
        scan_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        if p.discovering
            && let Some(until) = p.discover_until_ms
        {
            self.clock_labels.borrow_mut().scan = Some((scan_lbl.clone(), until));
        }
        bar.append(&scan_lbl);
        let trust_toggle = gtk::Button::with_label(if self.auto_trust.get() {
            "Trust: ON"
        } else {
            "Trust: OFF"
        });
        trust_toggle.add_css_class("flat-chip");
        trust_toggle.set_focus_on_click(false);
        let w = Rc::downgrade(self);
        trust_toggle.connect_clicked(move |_| {
            if let Some(b) = w.upgrade() {
                b.auto_trust.set(!b.auto_trust.get());
                b.rendered.borrow_mut().clear();
                b.render();
            }
        });
        bar.append(&trust_toggle);
        let scan_btn = gtk::Button::with_label(if p.discovering { "Stop" } else { "Scan" });
        scan_btn.add_css_class("flat-chip");
        scan_btn.set_focus_on_click(false);
        scan_btn.set_sensitive(p.busy.is_none());
        let (w, next_on) = (Rc::downgrade(self), !p.discovering);
        scan_btn.connect_clicked(move |_| {
            if let Some(b) = w.upgrade() {
                b.send(Request::Discover { on: next_on }, Some("discover".into()));
            }
        });
        bar.append(&scan_btn);
        self.list.append(&bar);

        // (a) Numeric Comparison.
        if let Some(c) = &p.confirm {
            let tile = gtk::Box::new(gtk::Orientation::Vertical, 8);
            tile.add_css_class("tile");
            tile.add_css_class("caution");
            tile.add_css_class("passkey");
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let title = label(&format!("{} shows a passkey", c.name), &["name"]);
            title.set_hexpand(true);
            top.append(&title);
            if let Some(deadline) = c.deadline_ms {
                let left = deadline.saturating_sub(now) / 1000;
                let timer = label(&format!("{left}s"), &["badge", "caution"]);
                self.clock_labels.borrow_mut().confirm = Some((timer.clone(), deadline));
                top.append(&timer);
            }
            tile.append(&top);
            tile.append(&label(&format_passkey(&c.passkey), &["passkey-digits"]));
            tile.append(&label(
                "Confirm only if the device shows the same six digits.",
                &["sub"],
            ));
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            for (text, accept) in [("Confirm", true), ("Reject", false)] {
                let b = gtk::Button::with_label(text);
                b.add_css_class("flat-chip");
                b.set_focus_on_click(false);
                let w = Rc::downgrade(self);
                b.connect_clicked(move |_| {
                    if let Some(board) = w.upgrade() {
                        board.answer(accept);
                    }
                });
                row.append(&b);
            }
            tile.append(&row);
            self.push_tile("confirm".into(), &tile);
        }

        // (b) DisplayPasskey / DisplayPinCode with live `entered` slots.
        if let Some(c) = &p.display {
            let tile = gtk::Box::new(gtk::Orientation::Vertical, 6);
            tile.add_css_class("tile");
            tile.add_css_class("frost");
            tile.add_css_class("passkey");
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let title = label(&format!("Type on {}, then Enter", c.name), &["name"]);
            title.set_hexpand(true);
            top.append(&title);
            let total = c.passkey.chars().count();
            top.append(&label(
                &format!("{}/{}", (c.entered as usize).min(total), total),
                &["badge", "frost"],
            ));
            tile.append(&top);
            let slots = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            slots.add_css_class("passkey-slots");
            slots.set_halign(gtk::Align::Center);
            for (i, ch) in c.passkey.chars().enumerate() {
                let l = label(&ch.to_string(), &["passkey-slot"]);
                l.set_xalign(0.5);
                if i < c.entered as usize {
                    l.add_css_class("done");
                } else if i == c.entered as usize {
                    l.add_css_class("next");
                }
                slots.append(&l);
            }
            let enter = label("\u{23ce}", &["passkey-slot"]);
            enter.set_xalign(0.5);
            if c.entered as usize >= total {
                enter.add_css_class("next");
            }
            slots.append(&enter);
            tile.append(&slots);
            let cancel = gtk::Button::with_label("Cancel pairing");
            cancel.add_css_class("flat-chip");
            cancel.set_focus_on_click(false);
            let w = Rc::downgrade(self);
            cancel.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.cancel_pair();
                }
            });
            tile.append(&cancel);
            self.list.append(&tile);
        }

        // (c) RequestPinCode / RequestPasskey input card.
        if let Some(pin) = &p.pin {
            let tile = gtk::Box::new(gtk::Orientation::Vertical, 8);
            tile.add_css_class("tile");
            tile.add_css_class("caution");
            tile.add_css_class("passkey");
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let title = label(
                &format!(
                    "{} requests a {}",
                    pin.name,
                    if pin.numeric_only { "passkey" } else { "PIN" }
                ),
                &["name"],
            );
            title.set_hexpand(true);
            top.append(&title);
            if let Some(deadline) = pin.deadline_ms {
                let left = deadline.saturating_sub(now) / 1000;
                let timer = label(&format!("{left}s"), &["badge", "caution"]);
                self.clock_labels.borrow_mut().pin = Some((timer.clone(), deadline));
                top.append(&timer);
            }
            tile.append(&top);
            let key = (pin.address.clone(), pin.numeric_only);
            let (entry, restore_focus) = if let Some((existing, had_focus, cursor, sel)) =
                preserved_pin.clone()
            {
                (existing, had_focus.then_some((cursor, sel)))
            } else {
                let e = gtk::Entry::new();
                e.set_placeholder_text(Some(if pin.numeric_only {
                    "6-digit passkey"
                } else {
                    "PIN (e.g. 0000)"
                }));
                let w = Rc::downgrade(self);
                let e_clone = e.clone();
                e.connect_activate(move |_| {
                    if let Some(b) = w.upgrade() {
                        let val = e_clone.text().trim().to_string();
                        if val.is_empty() {
                            b.notice
                                .flash("Enter a PIN first", Tone::Error, Tone::Error.lasts());
                            e_clone.grab_focus();
                        } else {
                            b.submit_pin(Some(val));
                        }
                    }
                });
                *self.pin_entry.borrow_mut() = Some((key, e.clone()));
                (e, Some((0, None)))
            };
            tile.append(&entry);
            let presets = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            presets.append(&label("Quick:", &["sub"]));
            for code in ["0000", "1234"] {
                let b = gtk::Button::with_label(code);
                b.add_css_class("flat-chip");
                b.set_focus_on_click(false);
                let e_clone = entry.clone();
                b.connect_clicked(move |_| {
                    e_clone.set_text(code);
                });
                presets.append(&b);
            }
            tile.append(&presets);
            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let submit = gtk::Button::with_label("Submit");
            submit.add_css_class("flat-chip");
            submit.set_focus_on_click(false);
            let (w, e_clone) = (Rc::downgrade(self), entry.clone());
            submit.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    let val = e_clone.text().trim().to_string();
                    if val.is_empty() {
                        b.notice
                            .flash("Enter a PIN first", Tone::Error, Tone::Error.lasts());
                        e_clone.grab_focus();
                    } else {
                        b.submit_pin(Some(val));
                    }
                }
            });
            actions.append(&submit);
            let cancel = gtk::Button::with_label("Cancel");
            cancel.add_css_class("flat-chip");
            cancel.set_focus_on_click(false);
            let w = Rc::downgrade(self);
            cancel.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.cancel_pair();
                }
            });
            actions.append(&cancel);
            tile.append(&actions);
            self.list.append(&tile);
            if let Some((cursor, sel)) = restore_focus {
                entry.grab_focus();
                if let Some((start, end)) = sel {
                    entry.select_region(start, end);
                } else {
                    entry.set_position(cursor);
                }
            }
        }

        // Just Works / stage progress strip while busy without an interactive modal.
        if let Some(addr) = &p.busy
            && p.confirm.is_none()
            && p.display.is_none()
            && p.pin.is_none()
        {
            let tile = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            tile.add_css_class("tile");
            tile.add_css_class("frost");
            let stage = p.stage.map(|st| st.label()).unwrap_or("pairing");
            let txt = label(&format!("{addr} \u{b7} {stage}\u{2026}"), &["sub"]);
            txt.set_hexpand(true);
            tile.append(&txt);
            let cancel = gtk::Button::with_label("Cancel");
            cancel.add_css_class("flat-chip");
            cancel.set_focus_on_click(false);
            let w = Rc::downgrade(self);
            cancel.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.cancel_pair();
                }
            });
            tile.append(&cancel);
            self.list.append(&tile);
        }

        // Last failure card with Retry + Escape Hatch.
        if let Some(err) = &p.error {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 7);
            card.add_css_class("tile");
            card.add_css_class("stop");
            card.append(&label(&format!("Could not pair {}", err.name), &["name"]));
            let why = label(&err.reason, &["sub"]);
            why.set_wrap(true);
            card.append(&why);
            let raw = label(&err.raw, &["error-well"]);
            raw.add_css_class("well");
            raw.set_wrap(true);
            raw.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            card.append(&raw);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let retry = gtk::Button::with_label("Retry Pair");
            retry.add_css_class("flat-chip");
            retry.set_focus_on_click(false);
            let (w, addr) = (Rc::downgrade(self), err.address.clone());
            retry.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.pair_device(&addr);
                }
            });
            row.append(&retry);
            let clean = gtk::Button::with_label("Clean Re-pair");
            clean.add_css_class("flat-chip");
            clean.set_focus_on_click(false);
            let target = s
                .devices
                .iter()
                .find(|d| {
                    d.address
                        .as_deref()
                        .is_some_and(|a| a.eq_ignore_ascii_case(&err.address))
                })
                .map(|d| d.id.clone())
                .unwrap_or_else(|| err.address.clone());
            let w = Rc::downgrade(self);
            clean.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.re_pair(&target);
                }
            });
            row.append(&clean);
            card.append(&row);
            self.list.append(&card);
        }

        let busy = p
            .busy
            .clone()
            .or_else(|| self.busy.borrow().contains("pair").then(String::new));
        self.section(if p.discovering {
            "NEARBY \u{b7} SORTED BY SIGNAL"
        } else {
            "NEARBY"
        });
        if p.nearby.is_empty() && p.unnamed.is_empty() {
            self.list.append(&widgets::empty(if p.discovering {
                "Looking for devices. Put yours in pairing mode."
            } else {
                "Scan paused. Click Scan to look for nearby devices."
            }));
        } else {
            for n in &p.nearby {
                let row = self.nearby_row(n, busy.as_deref(), false);
                self.push_tile(format!("pair:{}", n.address), &row);
            }
            if !p.unnamed.is_empty() {
                let well = gtk::Box::new(gtk::Orientation::Vertical, 4);
                well.add_css_class("well");
                well.add_css_class("unnamed-box");
                let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let expanded = self.show_unnamed.get();
                let count = p.unnamed.len();
                let title = label(
                    &format!(
                        "{} {count} unnamed BLE {}",
                        if expanded { "\u{25be}" } else { "\u{25b8}" },
                        if count == 1 { "device" } else { "devices" }
                    ),
                    &["unnamed-head"],
                );
                title.set_hexpand(true);
                head.append(&title);
                let toggle = gtk::Button::with_label(if expanded { "Hide" } else { "Show" });
                toggle.add_css_class("flat-chip");
                toggle.set_focus_on_click(false);
                let w = Rc::downgrade(self);
                toggle.connect_clicked(move |_| {
                    if let Some(b) = w.upgrade() {
                        b.show_unnamed.set(!b.show_unnamed.get());
                        b.rendered.borrow_mut().clear();
                        b.render();
                    }
                });
                head.append(&toggle);
                well.append(&head);
                if expanded {
                    for n in &p.unnamed {
                        well.append(&self.nearby_row(n, busy.as_deref(), true));
                    }
                }
                self.list.append(&well);
            }
        }
        self.list
            .append(&self.escape_hatch("Need PAN, OBEX, or raw CLI?"));
    }

    fn build_lights(self: &Rc<Self>, s: &Snapshot) {
        widgets::clear(&self.list);
        self.tiles.borrow_mut().clear();
        let l = &s.lights;
        if l.configured == 0 {
            self.list.append(&widgets::empty(
                "No key lights. Add a [[light]] to ~/.config/coupler/config.toml.",
            ));
            return;
        }
        // The switch: off when any is on, else the default preset.
        let busy = self.lights_busy.get();
        let switch = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        switch.add_css_class("tile");
        switch.add_css_class("switch");
        if l.on {
            switch.add_css_class("lit");
        }
        let bulb = label(
            if l.on {
                coupler_core::bar::BULB_ON
            } else {
                coupler_core::bar::BULB
            },
            &["glyph", "bulb"],
        );
        switch.append(&bulb);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        let state = match (l.reachable, l.on, &l.preset) {
            (0, _, _) => "Not answering".to_string(),
            (_, true, Some(p)) => format!("On: {p}"),
            (_, true, None) => "On".into(),
            (_, false, _) => "Off".into(),
        };
        text.append(&label(&state, &["name"]));
        let sub = match (&l.default_preset, l.on) {
            (_, true) => "Turn them off".to_string(),
            (Some(p), false) => format!("Turn them on: {p}"),
            (None, false) => "Turn them on".to_string(),
        };
        text.append(&label(
            &format!("{} of {} answering \u{b7} {sub}", l.reachable, l.configured),
            &["sub"],
        ));
        switch.append(&text);
        let b = gtk::Button::with_label(if busy {
            "\u{2026}"
        } else if l.on {
            "Off"
        } else {
            "On"
        });
        b.add_css_class("flat-chip");
        b.set_valign(gtk::Align::Center);
        b.set_sensitive(!busy && l.reachable > 0);
        describe(&b, &format!("{sub} (l)"));
        let w = Rc::downgrade(self);
        b.connect_clicked(move |_| {
            if let Some(board) = w.upgrade() {
                board.light_action(LightAction::Toggle);
            }
        });
        switch.append(&b);
        self.push_tile("switch".into(), &switch);
        if let (Some(preset), false) = (&l.applied, l.drift.is_empty()) {
            self.drift_tile(preset, &l.drift);
        }

        if !l.presets.is_empty() {
            self.section("PRESETS");
            for p in &l.presets {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                row.add_css_class("tile");
                row.add_css_class("preset");
                let active = l.on && l.preset.as_deref() == Some(p.name.as_str());
                if active {
                    row.add_css_class("active");
                }
                let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
                text.set_hexpand(true);
                let mut name = p.name.clone();
                if l.default_preset.as_deref() == Some(p.name.as_str()) {
                    name.push_str("  \u{b7} default");
                }
                text.append(&label(&name, &["name"]));
                text.append(&label(&p.summary, &["sub"]));
                row.append(&text);
                if active {
                    let on = label("on", &["badge", "go"]);
                    on.set_valign(gtk::Align::Center);
                    row.append(&on);
                }
                row.set_cursor_from_name(Some("pointer"));
                let click = gtk::GestureClick::new();
                let (w, name) = (Rc::downgrade(self), p.name.clone());
                click.connect_released(move |_, _, _, _| {
                    if let Some(board) = w.upgrade() {
                        board.light_action(LightAction::Preset(name.clone()));
                    }
                });
                row.add_controller(click);
                self.push_tile(format!("preset:{}", p.name), &row);
            }
        }

        self.build_tune(s);

        if s.mat.present || s.mat.permission_error.is_some() || !s.scenes.is_empty() {
            self.section("RIG & MAT");
            let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
            card.add_css_class("tile");
            if s.mat.present || s.mat.permission_error.is_some() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let name = label("MM700 doorway mat", &["name"]);
                name.set_hexpand(true);
                row.append(&name);
                let badge_text = if s.mat.permission_error.is_some() {
                    "udev needed"
                } else {
                    s.mat.reason.as_str()
                };
                row.append(&label(badge_text, &["badge"]));
                card.append(&row);
            }
            if !s.scenes.is_empty() {
                let wrap = kit::WrapBox::new(6, 4);
                for sc in &s.scenes {
                    let b = gtk::Button::with_label(&sc.name);
                    b.add_css_class("flat-chip");
                    set_class(
                        &b,
                        "active",
                        s.active_scene.as_deref() == Some(sc.name.as_str()),
                    );
                    let w = Rc::downgrade(self);
                    let name = sc.name.clone();
                    b.connect_clicked(move |_| {
                        if let Some(board) = w.upgrade() {
                            board.send(Request::Scene { name: name.clone() }, Some("scene".into()));
                        }
                    });
                    wrap.append(&b);
                }
                card.append(&wrap);
            }
            self.list.append(&card);
        }

        self.section("LIGHTS");
        for d in s.devices.iter().filter(|d| d.kind == Kind::Lights) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.add_css_class("tile");
            row.add_css_class("light");
            if !d.connected {
                row.add_css_class("away");
            }
            let glyph = label(
                if d.light.is_some_and(|l| l.on) {
                    coupler_core::bar::BULB_ON
                } else {
                    coupler_core::bar::BULB
                },
                &["glyph"],
            );
            row.append(&glyph);
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            text.set_hexpand(true);
            let mut name = d.name.clone();
            if let Some(r) = &d.role {
                name.push_str(&format!("  \u{b7} {r}"));
            }
            text.append(&label(&name, &["name"]));
            let state = match d.light {
                None => "not answering".to_string(),
                Some(l) if l.on => {
                    format!("on \u{b7} {}% \u{b7} {}K", l.brightness, kelvin(l.mireds))
                }
                Some(l) => format!(
                    "off \u{b7} set to {}% \u{b7} {}K",
                    l.brightness,
                    kelvin(l.mireds)
                ),
            };
            text.append(&label(&state, &["sub"]));
            row.append(&text);
            self.list.append(&row);
        }
    }

    fn build_log(&self) {
        widgets::clear(&self.list);
        self.tiles.borrow_mut().clear();
        let log = self.log.borrow();
        if log.is_empty() {
            self.list.append(&widgets::empty(
                "Connects and disconnects land here, not in your notifications.",
            ));
            return;
        }
        let now = coupler_core::now_ms();
        for e in log.iter() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.add_css_class("row");
            row.add_css_class("log");
            let when = label(&coupler_core::time::stamp(now, e.at), &["dim", "time"]);
            when.set_width_chars(16);
            row.append(&when);
            let name = label(&e.name, &[]);
            name.set_hexpand(true);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            row.append(&name);
            let what = label(&e.what, &["dim"]);
            if e.what == "connected" {
                what.add_css_class("go");
            }
            row.append(&what);
            self.list.append(&row);
        }
    }

    fn mark_selected(&self) {
        let sel = self.selected.borrow();
        for t in self.tiles.borrow().iter() {
            let on = sel.as_deref() == Some(t.id.as_str());
            // A drive's card is the kit's, every other tile the suite's.
            let class = if t.root.has_css_class("k-card") {
                "k-selected"
            } else {
                "selected"
            };
            set_class(&t.root, class, on);
        }
    }

    /// Moves the selection by `by` and scrolls it into view.
    fn step(&self, by: i32) {
        let cur_id = self.selected.borrow().clone();
        let next_info = {
            let tiles = self.tiles.borrow();
            let n = tiles.len();
            if n == 0 {
                return;
            }
            let cur = cur_id
                .as_deref()
                .and_then(|id| tiles.iter().position(|t| t.id == id));
            let next = match cur {
                None if by > 0 => 0,
                None => n - 1,
                Some(i) => (i as i32 + by).clamp(0, n as i32 - 1) as usize,
            };
            (tiles[next].id.clone(), tiles[next].root.clone())
        };
        *self.selected.borrow_mut() = Some(next_info.0);
        self.mark_selected();
        if let Some(r) = next_info.1.compute_bounds(&self.list) {
            let adj = self.scroll.vadjustment();
            let top = r.y() as f64 - 28.0;
            let bottom = (r.y() + r.height()) as f64 + 8.0;
            adj.set_value(widgets::reveal(adj.value(), adj.page_size(), top, bottom));
        }
    }

    /// Enter: connect or disconnect the device, set the preset, or flip the
    /// lights.
    fn activate(self: &Rc<Self>) {
        let Some(id) = self.selected.borrow().clone() else {
            return;
        };
        if !self.tiles.borrow().iter().any(|t| t.id == id) {
            return;
        }
        if id == "switch" {
            self.light_action(LightAction::Toggle);
            return;
        }
        if let Some(p) = id.strip_prefix("preset:") {
            self.light_action(LightAction::Preset(p.to_string()));
            return;
        }
        if id == "confirm" {
            self.answer(true);
            return;
        }
        if let Some(a) = id.strip_prefix("pair:") {
            self.pair_device(a);
            return;
        }
        if let Some(vid) = id.strip_prefix("drv:") {
            let vol = self
                .snap
                .borrow()
                .as_ref()
                .and_then(|s| s.volumes.iter().find(|v| v.id == vid).cloned());
            if let Some(v) = vol {
                use coupler_core::drives::VolumeState;
                match v.state {
                    VolumeState::Mounted => {
                        if let Some(mp) = v.mount_point {
                            self.open_mount_path(&mp);
                        }
                    }
                    VolumeState::Locked => self.drive_prompt_unlock(&v.id),
                    VolumeState::HeldWhileLocked if v.encrypted && !v.unlocked => {
                        self.drive_prompt_unlock(&v.id);
                    }
                    VolumeState::Unmounted | VolumeState::HeldWhileLocked => {
                        self.drive_mount(&v.id, false);
                    }
                    VolumeState::EjectBlocked => self.drive_eject(&v.id, false),
                    VolumeState::Error => {
                        if v.is_mounted() {
                            self.drive_eject(&v.id, false);
                        } else if v.encrypted && !v.unlocked {
                            self.drive_prompt_unlock(&v.id);
                        } else {
                            self.drive_mount(&v.id, false);
                        }
                    }
                    _ => {}
                }
            }
            return;
        }
        let dev = self
            .snap
            .borrow()
            .as_ref()
            .and_then(|s| s.device(&id).cloned());
        match dev {
            Some(d) if d.address.is_some() => {
                self.connect_device(&d.id, !d.bt_connected.unwrap_or(d.connected))
            }
            Some(d) => self.notice.flash(
                &format!("{} connects on its own", d.name),
                Tone::Info,
                Tone::Info.lasts(),
            ),
            None => {}
        }
    }

    fn nav_keys(&self) -> NavKeys {
        NavKeys {
            tabs: self.tabs.count(),
            filter: false,
            nested: self.view.get() == View::Devices && self.detail.borrow().is_some(),
            typing: false,
        }
    }

    fn key(self: &Rc<Self>, press: Press) -> glib::Propagation {
        if let Some(nav) = press.nav(self.nav_keys()) {
            match nav {
                Nav::Close => {
                    self.cancel_hold();
                    self.drawer.close(Close::Escape);
                }
                Nav::Back => {
                    if self.view.get() == View::Devices && self.detail.borrow().is_some() {
                        self.close_detail();
                    } else {
                        self.drawer.close(Close::Escape);
                    }
                }
                Nav::Tab(i) => {
                    if let Some(v) = self.tabs.nth(i) {
                        self.set_view(v);
                    }
                }
                Nav::NextTab | Nav::PrevTab => {
                    let by = if nav == Nav::NextTab { 1 } else { -1 };
                    if let Some(v) = self.tabs.step(by) {
                        self.set_view(v);
                    }
                }
                Nav::Filter => {}
            }
            return glib::Propagation::Stop;
        }
        if press.in_entry {
            return glib::Propagation::Proceed;
        }
        let detail_id = if self.view.get() == View::Devices {
            self.detail.borrow().clone()
        } else {
            None
        };
        if let Some(id) = detail_id {
            match press.key {
                gdk::Key::c if press.fresh => {
                    let dev = self
                        .snap
                        .borrow()
                        .as_ref()
                        .and_then(|s| s.device(&id))
                        .cloned();
                    if let Some(d) = dev
                        && d.address.is_some()
                    {
                        self.connect_device(&id, !d.bt_connected.unwrap_or(d.connected));
                    }
                }
                gdk::Key::t if press.fresh => {
                    let dev = self
                        .snap
                        .borrow()
                        .as_ref()
                        .and_then(|s| s.device(&id))
                        .cloned();
                    if let Some(d) = dev
                        && d.address.is_some()
                    {
                        self.set_trusted(&id, !d.trusted.unwrap_or(false));
                    }
                }
                _ if press.fresh && press.letter() == Some('r') && press.shift() => {
                    self.re_pair(&id)
                }
                gdk::Key::f if press.fresh => {
                    let bar = self.forget_bar.borrow().clone().unwrap_or_else(|| {
                        let b = widgets::hold_bar();
                        b.set_visible(true);
                        b
                    });
                    self.start_hold(id, Some(press.code), bar);
                }
                _ => return glib::Propagation::Proceed,
            }
            return glib::Propagation::Stop;
        }
        match press.key {
            gdk::Key::Down | gdk::Key::j => self.step(1),
            gdk::Key::Up | gdk::Key::k => self.step(-1),
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter if press.fresh => {
                if press.yields_enter(self.drawer.window()) {
                    return glib::Propagation::Proceed;
                }
                self.activate();
            }
            gdk::Key::l if press.fresh => self.light_action(LightAction::Toggle),
            gdk::Key::O if press.fresh && press.shift() => self.open_studio(None),
            gdk::Key::p if press.fresh && self.view.get() == View::Devices => {
                self.set_view(View::Pair);
            }
            gdk::Key::i if press.fresh && self.view.get() == View::Devices => {
                let sel_id = self.selected.borrow().clone();
                let open_id = sel_id.filter(|id| {
                    let in_tiles = self.tiles.borrow().iter().any(|t| t.id == *id);
                    in_tiles
                        && self
                            .snap
                            .borrow()
                            .as_ref()
                            .and_then(|s| s.device(id))
                            .is_some_and(|d| d.address.is_some())
                });
                if let Some(id) = open_id {
                    self.open_detail(id);
                }
            }
            gdk::Key::u if press.fresh && self.view.get() == View::Pair => {
                self.show_unnamed.set(!self.show_unnamed.get());
                self.rendered.borrow_mut().clear();
                self.render();
            }
            gdk::Key::e if press.fresh && self.view.get() == View::Drives => {
                if let Some(vid) = self
                    .selected
                    .borrow()
                    .as_deref()
                    .and_then(|s| s.strip_prefix("drv:"))
                    .map(String::from)
                {
                    self.drive_eject(&vid, false);
                }
            }
            gdk::Key::u if press.fresh && self.view.get() == View::Drives => {
                if let Some(vid) = self
                    .selected
                    .borrow()
                    .as_deref()
                    .and_then(|s| s.strip_prefix("drv:"))
                    .map(String::from)
                {
                    self.drive_prompt_unlock(&vid);
                }
            }
            gdk::Key::r if press.fresh && self.view.get() == View::Pair => {
                let state = self
                    .snap
                    .borrow()
                    .as_ref()
                    .map(|s| (s.pairing.busy.is_some(), !s.pairing.discovering));
                if let Some((false, on)) = state {
                    self.send(Request::Discover { on }, Some("discover".into()));
                }
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    /// Screenshot mode: saves the panel once it has settled.
    pub fn shoot(self: &Rc<Self>, out: std::path::PathBuf, app: gtk::Application) {
        self.drawer.spring().settle();
        self.shoot_widget(self.panel.clone().upcast(), out, app);
    }

    /// Screenshot mode for an arbitrary widget (e.g., unlock dialog overlay).
    pub fn shoot_widget(
        &self,
        widget: gtk::Widget,
        out: std::path::PathBuf,
        app: gtk::Application,
    ) {
        let tries = Rc::new(Cell::new(0));
        glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
            let (w, h) = (widget.width(), widget.height());
            let paintable = gtk::WidgetPaintable::new(Some(&widget));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, w as f64, h as f64);
            tries.set(tries.get() + 1);
            match (
                snapshot.to_node(),
                widget.native().and_then(|n| n.renderer()),
            ) {
                (Some(node), Some(renderer)) if w > 0 && h > 0 => {
                    let tex = renderer.render_texture(&node, None);
                    match tex.save_to_png(&out) {
                        Ok(()) => println!("{} {w}x{h}", out.display()),
                        Err(e) => eprintln!("coupler-board: {e}"),
                    }
                }
                _ if tries.get() < 30 => return glib::ControlFlow::Continue,
                _ => eprintln!("coupler-board: nothing to draw ({w}x{h})"),
            }
            app.quit();
            glib::ControlFlow::Break
        });
    }
}

fn apply_level_class(w: &impl IsA<gtk::Widget>, level: Level) {
    match level {
        Level::Red => w.add_css_class("stop"),
        Level::Amber => w.add_css_class("caution"),
        _ => {}
    }
}

fn percent_label(p: u8, level: Level) -> gtk::Label {
    let pct = label(&format!("{p}%"), &["percent"]);
    match level {
        Level::Red => pct.add_css_class("stop"),
        Level::Amber => pct.add_css_class("caution"),
        Level::Frost => pct.add_css_class("frost"),
        Level::Quiet => {}
    }
    pct
}

fn battery_meter(p: u8, level: Level) -> gtk::LevelBar {
    let m = widgets::meter(p as f64 / 100.0, false);
    widgets::set_status(&m, status_of(level));
    m
}

fn amber_chip(s: &Snapshot) -> &'static str {
    if s.low() > 0 || !s.calls.is_empty() {
        "charge soon"
    } else if s
        .adapter
        .as_ref()
        .is_some_and(|a| a.state == AdapterState::OnboardConflict)
    {
        "adapter conflict"
    } else if s.devices.iter().any(|d| {
        (d.connected || d.bt_connected == Some(true))
            && d.transport == Some(LinkTransport::Classic)
            && d.link_role == Some(LinkRole::Peripheral)
    }) {
        "link peripheral"
    } else {
        "attention"
    }
}

/// The window class of a terminal the drawer opens, for a window rule.
const TERMINAL_CLASS: &str = "io.github.nathanielinman.Coupler.terminal";

/// The terminal to open: `set` from the config, `$TERMINAL`, else the first
/// one installed.
fn terminal(set: &str) -> Option<String> {
    let named = |s: String| (!s.trim().is_empty()).then(|| s.trim().to_string());
    named(set.into())
        .or_else(|| std::env::var("TERMINAL").ok().and_then(named))
        .or_else(|| {
            [
                "kitty",
                "foot",
                "alacritty",
                "ghostty",
                "wezterm",
                "konsole",
                "gnome-terminal",
                "xterm",
            ]
            .into_iter()
            .find(|t| on_path(t))
            .map(String::from)
        })
}

/// The command that opens `program` in the terminal `term`. A `term` with
/// arguments of its own is used as written, the program after it.
fn in_terminal(term: &str, program: &str) -> Vec<String> {
    if term.contains(char::is_whitespace) {
        return term
            .split_whitespace()
            .chain([program])
            .map(String::from)
            .collect();
    }
    let name = term.rsplit('/').next().unwrap_or(term);
    let class = format!("--class={TERMINAL_CLASS}");
    let args: Vec<String> = match name {
        "kitty" | "alacritty" => vec!["--class".into(), TERMINAL_CLASS.into(), "-e".into()],
        "foot" => vec![format!("--app-id={TERMINAL_CLASS}")],
        "ghostty" => vec![class, "-e".into()],
        "wezterm" => vec![
            "start".into(),
            "--class".into(),
            TERMINAL_CLASS.into(),
            "--".into(),
        ],
        "gnome-terminal" => vec!["--".into()],
        _ => vec!["-e".into()],
    };
    let mut out = vec![term.to_string()];
    out.extend(args);
    out.push(program.into());
    out
}

fn format_passkey(raw: &str) -> String {
    if raw.len() == 6 && raw.chars().all(|c| c.is_ascii_digit()) {
        format!("{} {}", &raw[..3], &raw[3..])
    } else {
        raw.to_string()
    }
}

fn rssi_bars(rssi: i16) -> &'static str {
    if rssi >= -55 {
        "\u{2582}\u{2584}\u{2586}\u{2588}"
    } else if rssi >= -67 {
        "\u{2582}\u{2584}\u{2586}"
    } else if rssi >= -78 {
        "\u{2582}\u{2584}"
    } else {
        "\u{2582}"
    }
}

fn signal_quality(rssi: i16) -> &'static str {
    if rssi >= -55 {
        "Excellent"
    } else if rssi >= -67 {
        "Good"
    } else if rssi >= -78 {
        "Fair"
    } else {
        "Weak"
    }
}

fn should_load_log(view: View, shooting: bool) -> bool {
    !shooting && view == View::Log
}

/// The level a preset gives `role`: key, fill, back, or brightness for a
/// light without one.
fn slot<'a>(p: &'a mut Preset, role: Option<&str>) -> &'a mut Option<u8> {
    match role {
        Some("key") => &mut p.key,
        Some("fill") => &mut p.fill,
        Some("back") => &mut p.back,
        _ => &mut p.brightness,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn want_log_only_on_log_tab_outside_shot() {
        assert!(!should_load_log(View::Devices, false));
        assert!(!should_load_log(View::Lights, false));
        assert!(!should_load_log(View::Pair, false));
        assert!(!should_load_log(View::Log, true));
        assert!(should_load_log(View::Log, false));
    }

    /// Runs [`board_interactions_on_display`] in its own process, spinning up
    /// a private headless `gtk4-broadwayd` whenever available so CI and Docker
    /// execute the real GTK regression checks without skipping.
    #[test]
    fn board_interactions() {
        use std::os::unix::fs::PermissionsExt;
        struct TempGuard {
            child: Option<std::process::Child>,
            root: std::path::PathBuf,
        }
        impl Drop for TempGuard {
            fn drop(&mut self) {
                if let Some(child) = self.child.as_mut() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        let root = std::env::temp_dir().join(format!(
            "coupler-board-test-{}-{}",
            std::process::id(),
            coupler_core::now_ms()
        ));
        let mut guard = TempGuard { child: None, root };
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "drawer::tests::board_interactions_on_display",
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("COUPLER_RUNTIME_DIR", guard.root.join("coupler"))
        .env("COUPLER_CONFIG_DIR", guard.root.join("config"))
        .env("COUPLER_STATE_DIR", guard.root.join("state"));
        if on_path("gtk4-broadwayd") {
            let rt = guard.root.join("rt");
            std::fs::create_dir_all(&rt).unwrap();
            std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o700)).unwrap();
            let child = std::process::Command::new("gtk4-broadwayd")
                .args([
                    "--unixsocket",
                    &rt.join("http.sock").to_string_lossy(),
                    ":19",
                ])
                .env("XDG_RUNTIME_DIR", &rt)
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("DISPLAY")
                .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            guard.child = Some(child);
            let sock = rt.join("broadway20.socket");
            for _ in 0..50 {
                if sock.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            assert!(sock.exists(), "gtk4-broadwayd did not create {sock:?}");
            cmd.env("XDG_RUNTIME_DIR", &rt)
                .env("GDK_BACKEND", "broadway")
                .env("BROADWAY_DISPLAY", ":19")
                .env("GDK_DEBUG", "no-portals")
                .env("GIO_USE_VFS", "local")
                .env("GSETTINGS_BACKEND", "memory")
                .env("COUPLER_REQUIRE_DISPLAY", "1")
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("DISPLAY")
                .env_remove("HYPRLAND_INSTANCE_SIGNATURE");
        } else if std::env::var_os("WAYLAND_DISPLAY").is_some()
            || std::env::var_os("DISPLAY").is_some()
        {
            cmd.env("COUPLER_REQUIRE_DISPLAY", "1");
        }
        let out = cmd.output().unwrap();
        drop(guard);
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{text}");
        assert!(
            text.contains("1 passed") && !text.contains("skipped:"),
            "the board interaction test did not run: {text}"
        );
    }

    #[test]
    #[ignore = "run in a process of its own by `board_interactions`"]
    fn board_interactions_on_display() {
        use coupler_core::model::{Confirm, PinPrompt};
        if gtk::is_initialized() && !gtk::is_initialized_main_thread() {
            eprintln!("skipped: GTK belongs to another test's thread");
            return;
        }
        if gtk::init().is_err() {
            assert!(
                std::env::var_os("COUPLER_REQUIRE_DISPLAY").is_none(),
                "no display for board interaction tests"
            );
            eprintln!("skipped: no display");
            return;
        }

        let app = gtk::Application::new(None::<&str>, gtk::gio::ApplicationFlags::NON_UNIQUE);
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let (tx, _rx) = async_channel::unbounded();
        let b = Board::new(&app, tx, false);
        let press = |key: gdk::Key, mods: gdk::ModifierType| Press {
            key,
            code: 0,
            mods,
            fresh: true,
            in_entry: false,
        };
        let bt_dev = Device {
            id: "bt:df:53:2c:74:9a:18".into(),
            kind: Kind::Mouse,
            name: "MX Master 3S".into(),
            connected: true,
            battery_percent: Some(80),
            via: Via::Bluetooth,
            address: Some("DF:53:2C:74:9A:18".into()),
            trusted: Some(true),
            ..Default::default()
        };
        let snap = Snapshot {
            bluetooth: Some(true),
            devices: vec![bt_dev.clone()],
            ..Default::default()
        };
        b.load(snap.clone());

        // S2: selecting a device and pressing `i` opens details without panicking.
        b.step(1);
        assert_eq!(b.selected.borrow().as_deref(), Some("bt:df:53:2c:74:9a:18"));
        b.key(press(gdk::Key::i, gdk::ModifierType::empty()));
        assert_eq!(b.detail.borrow().as_deref(), Some("bt:df:53:2c:74:9a:18"));

        // N7 + S1: plain `r` and Caps Lock `R` (no Shift) do not re-pair;
        // Shift+R triggers re-pair without panicking.
        b.key(press(gdk::Key::r, gdk::ModifierType::empty()));
        assert_eq!(b.view.get(), View::Devices);
        assert_eq!(b.detail.borrow().as_deref(), Some("bt:df:53:2c:74:9a:18"));
        b.key(press(gdk::Key::R, gdk::ModifierType::empty()));
        assert_eq!(b.view.get(), View::Devices);
        assert_eq!(b.detail.borrow().as_deref(), Some("bt:df:53:2c:74:9a:18"));
        // N2: an active hold-to-forget is cancelled when the window goes inactive.
        b.key(press(gdk::Key::f, gdk::ModifierType::empty()));
        assert!(b.hold.borrow().is_some());
        assert!(!b.drawer.window().is_active());
        b.drawer.window().notify("is-active");
        assert!(b.hold.borrow().is_none());
        b.key(press(gdk::Key::R, gdk::ModifierType::SHIFT_MASK));
        assert_eq!(b.view.get(), View::Pair);
        assert!(b.detail.borrow().is_none());

        // S3: removing the open device from a snapshot closes details without panicking.
        b.set_view_inner(View::Devices, false);
        b.open_detail(bt_dev.id.clone());
        let empty_snap = Snapshot {
            bluetooth: Some(true),
            ..Default::default()
        };
        b.load(empty_snap);
        assert!(b.detail.borrow().is_none());

        // A slider just moved holds the list still, but not another view.
        b.load(snap.clone());
        b.sidetone_moved(90);
        b.set_view_inner(View::Lights, false);
        assert!(b.tiles.borrow().is_empty());
        b.set_view_inner(View::Devices, false);
        assert_eq!(b.tiles.borrow().len(), 1);

        // S5: selection tracks tile id across reorder, and clears when confirm appears.
        let now = coupler_core::now_ms();
        let n1 = Nearby {
            address: "AA:00:00:00:00:01".into(),
            name: "First".into(),
            kind: Kind::Keyboard,
            rssi: Some(-50),
            ..Default::default()
        };
        let n2 = Nearby {
            address: "AA:00:00:00:00:02".into(),
            name: "Second".into(),
            kind: Kind::Controller,
            rssi: Some(-60),
            ..Default::default()
        };
        let mut pair_snap = Snapshot {
            bluetooth: Some(true),
            ..Default::default()
        };
        pair_snap.pairing.discovering = true;
        pair_snap.pairing.discover_until_ms = Some(now + 90_000);
        pair_snap.pairing.nearby = vec![n1.clone(), n2.clone()];
        b.load(pair_snap.clone());
        b.set_view_inner(View::Pair, false);
        b.step(1);
        b.step(1);
        assert_eq!(
            b.selected.borrow().as_deref(),
            Some("pair:AA:00:00:00:00:02")
        );
        pair_snap.pairing.nearby = vec![n2, n1];
        b.load(pair_snap.clone());
        assert_eq!(
            b.selected.borrow().as_deref(),
            Some("pair:AA:00:00:00:00:02")
        );
        pair_snap.pairing.confirm = Some(Confirm {
            address: "AA:00:00:00:00:01".into(),
            name: "First".into(),
            passkey: "123456".into(),
            entered: 0,
            deadline_ms: Some(now + 25_000),
        });
        b.load(pair_snap.clone());
        assert!(b.selected.borrow().is_none());

        // S4 + N1: countdown updates modify labels in place without replacing the PIN entry,
        // and returning to Pair keeps the entry intact and focuses cleanly.
        pair_snap.pairing.confirm = None;
        pair_snap.pairing.pin = Some(PinPrompt {
            address: "AA:00:00:00:00:01".into(),
            name: "First".into(),
            numeric_only: false,
            deadline_ms: Some(now + 10_500),
        });
        b.load(pair_snap);
        let entry = b
            .pin_entry
            .borrow()
            .as_ref()
            .map(|(_, e)| e.clone())
            .unwrap();
        entry.set_text("1234");
        let pin_lbl_before = b
            .clock_labels
            .borrow()
            .pin
            .as_ref()
            .map(|(l, _)| l.text().to_string())
            .unwrap();
        if let Some((_, deadline)) = b.clock_labels.borrow_mut().pin.as_mut() {
            *deadline = coupler_core::now_ms().saturating_add(5_200);
        }
        b.update_clocks();
        let pin_lbl_after = b
            .clock_labels
            .borrow()
            .pin
            .as_ref()
            .map(|(l, _)| l.text().to_string())
            .unwrap();
        assert_ne!(pin_lbl_before, pin_lbl_after);
        assert_eq!(entry.text().as_str(), "1234");
        assert_eq!(b.pin_entry.borrow().as_ref().map(|(_, e)| e), Some(&entry));
        b.set_view_inner(View::Devices, false);
        b.set_view_inner(View::Pair, false);
        assert_eq!(b.pin_entry.borrow().as_ref().map(|(_, e)| e), Some(&entry));
        // N1: opening the drawer with an active PIN prompt jumps to Pair and
        // leaves focus on the PIN entry after bar-anchor's idle focus pass.
        if std::env::var("GDK_BACKEND").ok().as_deref() == Some("broadway") {
            b.set_view_inner(View::Devices, false);
            b.shooting.set(false);
            b.show(None);
            assert_eq!(b.view.get(), View::Pair);
            while glib::MainContext::default().iteration(false) {}
            let focused = gtk::prelude::GtkWindowExt::focus(b.drawer.window());
            assert!(
                focused.as_ref().is_some_and(
                    |f| f == entry.upcast_ref::<gtk::Widget>() || f.is_ancestor(&entry)
                ),
                "expected PIN entry focused after show(), got {focused:?}"
            );
            assert_eq!(entry.text().as_str(), "1234");
            b.drawer.close(Close::Asked);
        }
        // Error-only Drives snapshot must render a visible card with Retry (not disappear).
        let err_snap = Snapshot {
            bluetooth: Some(true),
            volumes: vec![coupler_core::drives::Volume {
                id: "uuid:err-1".into(),
                label: "BROKEN".into(),
                device: "/dev/sde1".into(),
                state: coupler_core::drives::VolumeState::Error,
                error: Some("mount failed: permission denied".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        b.load(err_snap);
        b.set_view_inner(View::Drives, false);
        assert_eq!(
            b.tiles.borrow().len(),
            1,
            "error-only Drives snapshot must render a visible card"
        );
        assert_eq!(b.tiles.borrow()[0].id, "drv:uuid:err-1");

        // Devices tab shows Android phones (ready, missing wireless, lease, adb mismatch)
        // cleanly even when there are no Bluetooth devices.
        let phone_snap = Snapshot {
            bluetooth: Some(true),
            phones: coupler_core::phones::PhonesState {
                enabled: true,
                scrcpy_available: true,
                adb_path: Some("/home/nate/Android/Sdk/platform-tools/adb".into()),
                adb_mismatch: Some(coupler_core::phones::AdbMismatch {
                    running: "/usr/bin/adb".into(),
                    expected: "/home/nate/Android/Sdk/platform-tools/adb".into(),
                }),
                phones: vec![
                    coupler_core::phones::Phone {
                        id: "phone:pixel".into(),
                        name: "Pixel 10 Pro XL".into(),
                        serial: "adb-62250DLCQ000SE-AMMWV0._adb-tls-connect._tcp".into(),
                        android_version: Some("17".into()),
                        state: coupler_core::phones::PhoneState::Ready,
                        reachable: true,
                        transport: coupler_core::phones::PhoneTransport::Wireless,
                        battery_percent: Some(85),
                        charging: Some(false),
                        screen: Some(coupler_core::phones::ScreenState::AwakeUnlocked),
                        locked_by: Some(coupler_core::phones::PhoneLease {
                            holder: "agent-a".into(),
                            pid: Some(4242),
                            pid_start_ticks: None,
                            token: 1,
                            since_ms: 1000,
                            expires_ms: None,
                            phone_name: "Pixel 10 Pro XL".into(),
                            phone_serial: "adb-62250DLCQ000SE-AMMWV0._adb-tls-connect._tcp".into(),
                            hardware_serial: Some("62250DLCQ000SE".into()),
                        }),
                        ..Default::default()
                    },
                    coupler_core::phones::Phone {
                        id: "phone:moto".into(),
                        name: "Moto G 2026".into(),
                        serial: "ZT422DG9VN".into(),
                        state: coupler_core::phones::PhoneState::Missing,
                        reachable: false,
                        wireless_hint: true,
                        action_needed: Some(
                            "unreachable over Wi-Fi (check phone VPN or Wireless debugging)".into(),
                        ),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            ..Default::default()
        };
        b.load(phone_snap);
        b.set_view_inner(View::Devices, false);
        assert_eq!(b.tiles.borrow().len(), 2);
        assert_eq!(b.tiles.borrow()[0].id, "phone:pixel");
        assert_eq!(b.tiles.borrow()[1].id, "phone:moto");
        b.drawer.window().destroy();
    }

    #[test]
    fn css_uses_tokens_and_em_floor() {
        assert_eq!(
            kit::has_hex_color(APP_CSS),
            None,
            "style.css must strictly use @ba_* tokens (no hex literals)"
        );
        assert!(
            !APP_CSS.contains("color: @ba_idle"),
            "text must use @ba_dim instead of @ba_idle"
        );
        for line in APP_CSS.lines() {
            if let Some(pos) = line.find("font-size:") {
                let val = line[pos + "font-size:".len()..]
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim();
                if let Some(em) = val.strip_suffix("em") {
                    let parsed: f64 = em.trim().parse().expect("valid em font size");
                    assert!(
                        parsed >= 0.81,
                        "font-size {val} is below Tablet 0.81em floor: {line}"
                    );
                }
                assert!(
                    !val.ends_with("px"),
                    "use em font-size instead of px: {line}"
                );
            }
        }
    }

    #[test]
    #[ignore = "requires an isolated display (xvfb-run / broadway)"]
    fn drawer_audit_fits_width_and_font_floor() {
        if gtk::init().is_err() {
            return;
        }
        let app = gtk::Application::new(None::<&str>, gtk::gio::ApplicationFlags::NON_UNIQUE);
        let _ = app.register(None::<&gtk::gio::Cancellable>);
        let (tx, _rx) = async_channel::unbounded();
        let b = Board::new(&app, tx, false);
        b.shooting.set(true);
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let base_w = b.cfg.borrow().drawer.width;
        for (scale_name, scale, is_large) in [
            ("default", bar_anchor::config::Scale::Default, false),
            ("large", bar_anchor::config::Scale::Large, true),
        ] {
            let bcfg = bar_anchor::config::Config {
                scale,
                ..bar_anchor::config::Config::default()
            };
            let prov = gtk::CssProvider::new();
            if is_large {
                prov.load_from_string(&bar_anchor::look::base_css_for(&bcfg));
                gtk::style_context_add_provider_for_display(
                    &display,
                    &prov,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 5,
                );
                b.drawer.window().add_css_class("scale-large");
            }
            let cap = bcfg.effective_width(base_w).round() as i32;
            let floor = kit::DEFAULT_FONT_FLOOR_PX * scale.factor();
            for view in View::ALL {
                b.set_view_inner(view, false);
                while glib::MainContext::default().iteration(false) {}
                let ctx = format!("{scale_name}/{view:?}");
                kit::assert_width_fit(&b.panel, cap, &ctx);
                kit::assert_font_floor(&b.panel, floor, &ctx);
            }
            if is_large {
                b.drawer.window().remove_css_class("scale-large");
                gtk::style_context_remove_provider_for_display(&display, &prov);
            }
        }
        b.drawer.window().destroy();
    }
}
