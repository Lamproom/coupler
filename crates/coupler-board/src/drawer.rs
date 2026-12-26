//! The drawer: every device on the desk, from the bar's lamp.
//!
//! Four views: Devices (batteries and Bluetooth, connected first, with
//! Connect and Disconnect for paired Bluetooth devices), Lights (on, off,
//! the presets, drift, sliders and each light), Pair (nearby Bluetooth
//! devices and passkey confirmation) and Log (connects and disconnects
//! from the history, read off the GTK thread). The keys are bar-anchor's
//! convention plus j and k to move, Enter to connect or disconnect, and l
//! for the lights.

use bar_anchor::Anchor;
use bar_anchor::drawer::{Close, Drawer, Opening, Options, ToggleAction};
use bar_anchor::keys::{self, Nav, NavKeys, Press};
use bar_anchor::link::Link;
use bar_anchor::widgets::{self, Footer, Header, Notice, Status, Tabs, Tone, label};
use coupler_core::config::{Config, Preset, kelvin};
use coupler_core::model::{Device, Kind, Level, Snapshot, Via};
use coupler_core::protocol::{Event, LightAction, Request};
use coupler_core::store::Event as LogEvent;
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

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
}

/// Coupler's own widgets, over bar-anchor's look.
pub const APP_CSS: &str = include_str!("style.css");

/// How far back the Log view reaches, and how much it shows.
const LOG_DAYS: u64 = 14;
const LOG_ROWS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Devices,
    Lights,
    Pair,
    Log,
}

impl View {
    const ALL: [View; 4] = [View::Devices, View::Lights, View::Pair, View::Log];

    fn label(self) -> &'static str {
        match self {
            View::Devices => "Devices",
            View::Lights => "Lights",
            View::Pair => "Pair",
            View::Log => "Log",
        }
    }

    pub fn parse(s: &str) -> Option<View> {
        match s {
            "devices" => Some(View::Devices),
            "lights" => Some(View::Lights),
            "pair" => Some(View::Pair),
            "log" => Some(View::Log),
            _ => None,
        }
    }
}

/// The tooltip, and the name a screen reader reads instead of a glyph.
fn describe(w: &impl IsA<gtk::Widget>, tip: &str) {
    w.set_tooltip_text(Some(tip));
    w.upcast_ref::<gtk::Widget>()
        .update_property(&[gtk::accessible::Property::Label(tip)]);
}

fn set_class(w: &impl IsA<gtk::Widget>, class: &str, on: bool) {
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
    } else {
        "not connected".into()
    }
}

struct Tile {
    id: String,
    root: gtk::Box,
}

pub struct Board {
    pub drawer: Rc<Drawer>,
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
    selected: Cell<Option<usize>>,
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
    /// Until then the Lights tab is not rebuilt, so a drag is not cut off.
    tuning_until: Cell<Option<std::time::Instant>>,
}

impl Board {
    /// `layer` false draws into a plain window, for screenshots.
    pub fn new(app: &gtk::Application, tx: async_channel::Sender<Msg>, layer: bool) -> Rc<Board> {
        let (cfg, cfg_error) = Config::load();
        let header = Header::new("COUPLER");
        header.lamp.set_text(coupler_core::bar::BLUETOOTH);
        header.set_tone(Status::Idle, "quiet");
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
        let tabs = Tabs::new(&items, false);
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
        bar_anchor::look::install(
            drawer.window(),
            "coupler",
            APP_CSS,
            Some(coupler_core::paths::style_file()),
        );
        bar_anchor::look::set_font(cfg.theme.font.as_deref());

        let b = Rc::new(Board {
            drawer,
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
            selected: Cell::new(None),
            busy: RefCell::new(HashSet::new()),
            lights_busy: Cell::new(false),
            rendered: RefCell::new(String::new()),
            log: RefCell::new(vec![]),
            shooting: Cell::new(!layer),
            tune: RefCell::new(None),
            tune_gen: Cell::new(0),
            tuning_until: Cell::new(None),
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
            if let Some(b) = w.upgrade()
                && b.view.get() == View::Pair
                && !b.shooting.get()
            {
                b.send(Request::Discover { on: false }, Some("discover".into()));
            }
        });
        let w = Rc::downgrade(self);
        keys::attach(self.drawer.window(), move |press| match w.upgrade() {
            Some(b) => b.key(press),
            None => glib::Propagation::Proceed,
        });
    }

    /// Sends a request off the GTK thread; what it did comes back as
    /// [`Msg::Done`].
    fn send(&self, req: Request, id: Option<String>) {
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
                *self.cfg.borrow_mut() = cfg;
            }
            Msg::Done { id, said } => {
                match id.as_deref() {
                    None => self.lights_busy.set(false),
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
                    Some(id) => {
                        self.busy.borrow_mut().remove(id);
                    }
                }
                if let Err(e) = said {
                    self.notice.flash(&e, Tone::Error, Tone::Error.lasts());
                }
                self.rendered.borrow_mut().clear();
                self.render();
            }
            Msg::Log(events) => {
                *self.log.borrow_mut() = events;
                if self.view.get() == View::Log && (self.drawer.is_open() || self.shooting.get()) {
                    self.rendered.borrow_mut().clear();
                    self.render();
                }
            }
        }
    }

    fn event(self: &Rc<Self>, e: Event) {
        match e {
            Event::Snapshot { snapshot } => self.load(*snapshot),
            Event::Show { anchor } => self.show(anchor),
            Event::Toggle { anchor } => match self.drawer.toggle(true) {
                ToggleAction::Hide => self.hide(),
                ToggleAction::Open | ToggleAction::Switch => self.show(anchor),
                ToggleAction::Ignore => {}
            },
            Event::Hide => self.hide(),
            Event::Quit => self.drawer.exit(0),
        }
    }

    pub fn load(self: &Rc<Self>, s: Snapshot) {
        if !self.online.replace(true) {
            self.notice.set_offline(None);
        }
        *self.snap.borrow_mut() = Some(s);
        if self.drawer.is_open() || self.shooting.get() {
            self.render();
        }
    }

    /// For screenshots: the log comes from the caller, not the disk.
    pub fn set_log(&self, events: Vec<LogEvent>) {
        *self.log.borrow_mut() = events;
    }

    /// Whether the drawer is idle enough to exit while closed.
    pub fn can_idle_exit(&self) -> bool {
        !self.lights_busy.get()
            && self.busy.borrow().is_empty()
            && self
                .snap
                .borrow()
                .as_ref()
                .is_none_or(|s| s.pairing.busy.is_none() && s.pairing.confirm.is_none())
    }

    pub fn show(self: &Rc<Self>, anchor: Option<Anchor>) {
        let w = Rc::downgrade(self);
        self.drawer.open(anchor, move |opening| {
            if let Some(b) = w.upgrade() {
                if opening == Opening::Fresh {
                    b.selected.set(None);
                    b.scroll.vadjustment().set_value(0.0);
                    if b.view.get() == View::Pair && !b.shooting.get() {
                        b.send(Request::Discover { on: true }, Some("discover".into()));
                    }
                    b.rendered.borrow_mut().clear();
                    b.want_log();
                }
                b.render();
            }
        });
    }

    fn hide(self: &Rc<Self>) {
        self.drawer.close(Close::Asked);
    }

    pub fn set_view(self: &Rc<Self>, v: View) {
        let was = self.view.replace(v);
        // Discovery runs while the Pair tab is open.
        if was != v && (v == View::Pair || was == View::Pair) && !self.shooting.get() {
            self.send(
                Request::Discover {
                    on: v == View::Pair,
                },
                Some("discover".into()),
            );
        }
        self.tabs.select(v);
        self.selected.set(None);
        self.scroll.vadjustment().set_value(0.0);
        if v == View::Log {
            self.want_log();
        }
        self.rendered.borrow_mut().clear();
        self.render();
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
        self.tabs
            .set_badge(View::Pair, s.pairing.confirm.is_some().then_some(1), true);
        self.footer.set_hints(match self.view.get() {
            View::Devices => &[
                ("j/k", "move"),
                ("\u{23ce}", "connect"),
                ("l", "lights"),
                ("Esc", ""),
            ],
            View::Lights => &[
                ("j/k", "move"),
                ("\u{23ce}", "set"),
                ("l", "lights"),
                ("Esc", ""),
            ],
            View::Pair => &[("j/k", "move"), ("\u{23ce}", "pair"), ("Esc", "")],
            View::Log => &[("l", "lights"), ("Esc", "")],
        });
        let sig = format!(
            "{:?}|{:?}|{:?}|{}|{}",
            self.view.get(),
            s,
            self.busy.borrow(),
            self.lights_busy.get(),
            self.log.borrow().len()
        );
        // Mid-drag on a slider: rebuild once it settles.
        if let Some(until) = self.tuning_until.get()
            && self.view.get() == View::Lights
        {
            let now = std::time::Instant::now();
            if until > now {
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
            match self.view.get() {
                View::Devices => self.build_devices(&s),
                View::Lights => self.build_lights(&s),
                View::Pair => self.build_pair(&s),
                View::Log => self.build_log(),
            }
        }
        if let Some(i) = self.selected.get()
            && i >= self.tiles.borrow().len()
        {
            self.selected.set(None);
        }
        self.mark_selected();
    }

    fn render_header(&self, s: &Snapshot) {
        let lamp = s.lamp.as_deref().and_then(|id| s.device(id));
        self.header.lamp.set_text(match lamp {
            Some(d) => d.kind.glyph(),
            None if s.bluetooth == Some(false) => coupler_core::bar::BLUETOOTH_OFF,
            None => coupler_core::bar::BLUETOOTH,
        });
        let (status, chip) = if s.pairing.confirm.is_some() {
            (Status::Stop, "confirm passkey")
        } else {
            match s.level {
                Level::Red => (Status::Stop, "nearly empty"),
                Level::Amber => (Status::Caution, "charge soon"),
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
            1 => sub.push_str(" \u{b7} 1 needs a charge"),
            n => sub.push_str(&format!(" \u{b7} {n} need a charge")),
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

    fn build_devices(self: &Rc<Self>, s: &Snapshot) {
        widgets::clear(&self.list);
        self.tiles.borrow_mut().clear();
        let devices: Vec<&Device> = s
            .devices
            .iter()
            .filter(|d| d.kind != Kind::Lights)
            .collect();
        if devices.is_empty() {
            let text = match s.bluetooth {
                None => "Bluetooth is not running, and no batteries are in sight.",
                Some(false) => "Bluetooth is off. Pair or connect devices once it is on.",
                Some(true) => "No devices yet. Open the Pair tab to pair one.",
            };
            self.list.append(&widgets::empty(text));
            return;
        }
        if s.bluetooth == Some(false) {
            self.list
                .append(&label("Bluetooth is off", &["dim", "note-line"]));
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
    }

    fn device_tile(self: &Rc<Self>, d: &Device, s: &Snapshot, now: u64) -> gtk::Box {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("tile");
        root.add_css_class("device");
        let level = d.level(&s.thresholds);
        match level {
            Level::Red => root.add_css_class("stop"),
            Level::Amber => root.add_css_class("caution"),
            _ => {}
        }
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
        if let Some(h) = d.hours_left {
            sub.push(format!("{} left", coupler_core::forecast::words(h)));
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
        top.append(&text);
        if let Some(p) = d.battery_percent {
            let pct = label(&format!("{p}%"), &["percent"]);
            pct.set_valign(gtk::Align::Center);
            match level {
                Level::Red => pct.add_css_class("stop"),
                Level::Amber => pct.add_css_class("caution"),
                Level::Frost => pct.add_css_class("frost"),
                Level::Quiet => {}
            }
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
            let m = widgets::meter(p as f64 / 100.0, false);
            widgets::set_status(&m, status_of(level));
            root.append(&m);
        }
        root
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

    fn answer(self: &Rc<Self>, accept: bool) {
        self.send(Request::Confirm { accept }, Some("confirm".into()));
    }

    fn pair_device(self: &Rc<Self>, address: &str) {
        if self.busy.borrow().contains("pair") {
            return;
        }
        self.busy.borrow_mut().insert("pair".into());
        self.send(
            Request::Pair {
                address: address.to_string(),
            },
            Some("pair".into()),
        );
        self.rendered.borrow_mut().clear();
        self.render();
    }

    /// Nearby devices to pair, and the passkey a pairing asks about.
    fn build_pair(self: &Rc<Self>, s: &Snapshot) {
        widgets::clear(&self.list);
        self.tiles.borrow_mut().clear();
        let p = &s.pairing;
        if s.bluetooth != Some(true) {
            self.list.append(&widgets::empty(
                "Bluetooth is off. Turn it on to pair a device.",
            ));
            return;
        }
        if let Some(c) = &p.confirm {
            let tile = gtk::Box::new(gtk::Orientation::Vertical, 8);
            tile.add_css_class("tile");
            tile.add_css_class("stop");
            tile.add_css_class("passkey");
            tile.append(&label(&format!("{} shows a passkey", c.name), &["name"]));
            tile.append(&label(&c.passkey, &["passkey-digits"]));
            tile.append(&label(
                "Confirm only if the device shows the same six digits.",
                &["sub"],
            ));
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            for (text, accept) in [("Confirm", true), ("Reject", false)] {
                let b = gtk::Button::with_label(text);
                b.add_css_class("flat-chip");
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
        if let Some(c) = &p.display {
            let tile = gtk::Box::new(gtk::Orientation::Vertical, 6);
            tile.add_css_class("tile");
            tile.add_css_class("passkey");
            tile.append(&label(
                &format!("Type this on {}, then Enter", c.name),
                &["name"],
            ));
            tile.append(&label(&c.passkey, &["passkey-digits"]));
            self.list.append(&tile);
        }
        let busy = p
            .busy
            .clone()
            .or_else(|| self.busy.borrow().contains("pair").then(String::new));
        self.section(if p.discovering {
            "NEARBY \u{b7} LOOKING"
        } else {
            "NEARBY"
        });
        if p.nearby.is_empty() {
            self.list.append(&widgets::empty(if p.discovering {
                "Looking for devices. Put yours in pairing mode."
            } else {
                "Not looking. Open this tab again to look for devices."
            }));
            return;
        }
        for n in &p.nearby {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.add_css_class("tile");
            row.add_css_class("device");
            let glyph = label(n.kind.glyph(), &["glyph"]);
            glyph.set_valign(gtk::Align::Center);
            row.append(&glyph);
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            text.set_hexpand(true);
            let name = label(&n.name, &["name"]);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            text.append(&name);
            text.append(&label(
                &format!("{} \u{b7} not paired", n.kind.as_str()),
                &["sub"],
            ));
            row.append(&text);
            let this = busy.as_deref() == Some(n.address.as_str());
            let b = gtk::Button::with_label(if this { "Pairing\u{2026}" } else { "Pair" });
            b.add_css_class("flat-chip");
            b.set_valign(gtk::Align::Center);
            b.set_sensitive(busy.is_none());
            describe(
                &b,
                &format!("Pair, trust and connect {} (\u{23ce})", n.name),
            );
            let (w, a) = (Rc::downgrade(self), n.address.clone());
            b.connect_clicked(move |_| {
                if let Some(board) = w.upgrade() {
                    board.pair_device(&a);
                }
            });
            row.append(&b);
            self.push_tile(format!("pair:{}", n.address), &row);
        }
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
        let sel = self.selected.get();
        for (i, t) in self.tiles.borrow().iter().enumerate() {
            set_class(&t.root, "selected", Some(i) == sel);
        }
    }

    /// Moves the selection by `by` and scrolls it into view.
    fn step(&self, by: i32) {
        let n = self.tiles.borrow().len();
        if n == 0 {
            return;
        }
        let next = match self.selected.get() {
            None if by > 0 => 0,
            None => n - 1,
            Some(i) => (i as i32 + by).clamp(0, n as i32 - 1) as usize,
        };
        self.selected.set(Some(next));
        self.mark_selected();
        if let Some(t) = self.tiles.borrow().get(next)
            && let Some(r) = t.root.compute_bounds(&self.list)
        {
            let adj = self.scroll.vadjustment();
            let top = r.y() as f64 - 28.0;
            let bottom = (r.y() + r.height()) as f64 + 8.0;
            adj.set_value(widgets::reveal(adj.value(), adj.page_size(), top, bottom));
        }
    }

    /// Enter: connect or disconnect the device, set the preset, or flip the
    /// lights.
    fn activate(self: &Rc<Self>) {
        let Some(i) = self.selected.get() else {
            return;
        };
        let Some(id) = self.tiles.borrow().get(i).map(|t| t.id.clone()) else {
            return;
        };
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
            nested: false,
            typing: false,
        }
    }

    fn key(self: &Rc<Self>, press: Press) -> glib::Propagation {
        if let Some(nav) = press.nav(self.nav_keys()) {
            match nav {
                Nav::Close | Nav::Back => {
                    self.drawer.close(Close::Escape);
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
        match press.key {
            gdk::Key::Down | gdk::Key::j => self.step(1),
            gdk::Key::Up | gdk::Key::k => self.step(-1),
            gdk::Key::Return | gdk::Key::KP_Enter if press.fresh => self.activate(),
            gdk::Key::l if press.fresh => self.light_action(LightAction::Toggle),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    /// Screenshot mode: saves the panel once it has settled.
    pub fn shoot(self: &Rc<Self>, out: std::path::PathBuf, app: gtk::Application) {
        self.drawer.spring().settle();
        let widget: gtk::Widget = self.panel.clone().upcast();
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
}
