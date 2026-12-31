//! Tier 5 Open Mode for Coupler: "Desk Rig Studio".
//!
//! Shares the running `coupler-board` process, daemon subscription, and
//! `bar-anchor` design-language tokens across all eight Lamproom palettes.

use crate::drawer::{APP_CSS, set_class};
use bar_anchor::keys::{self, Nav, NavKeys};
use bar_anchor::kit::{self, Emphasis};
use bar_anchor::look::Ink;
use bar_anchor::widgets::{self, Status, Tone};
use coupler_core::camera::{CameraAction, CameraControlKind};
use coupler_core::config::{CameraPreset, Scene};
use coupler_core::mm700::{self, MatAction, MatMode, ZoneColors};
use coupler_core::model::{Device, Kind, Level, Snapshot};
use coupler_core::protocol::LightAction;
use coupler_core::protocol::Request;
use gtk::cairo;
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudioView {
    Rig,
    Scenes,
    Devices,
    Camera,
}

impl StudioView {
    pub const ALL: [StudioView; 4] = [
        StudioView::Rig,
        StudioView::Scenes,
        StudioView::Devices,
        StudioView::Camera,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StudioView::Rig => "Rig",
            StudioView::Scenes => "Scenes",
            StudioView::Devices => "Devices & Battery",
            StudioView::Camera => "Camera & Mat",
        }
    }

    pub fn parse(s: &str) -> Option<StudioView> {
        match s {
            "rig" | "studio" => Some(StudioView::Rig),
            "scenes" | "studio-scenes" => Some(StudioView::Scenes),
            "devices" | "battery" | "studio-devices" => Some(StudioView::Devices),
            "camera" | "mat" | "studio-camera" => Some(StudioView::Camera),
            _ => None,
        }
    }
}

/// One battery reading point for the Cairo drain history chart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BatteryPoint {
    pub at: u64,
    pub percent: u8,
}

type SendFn = Rc<dyn Fn(Request, Option<String>)>;
type FieldWrite = Box<dyn Fn(&mut SceneDraft, String)>;

#[derive(Clone, Default)]
struct SceneDraft {
    name: String,
    description: String,
    lights: String,
    mat: String,
    camera: String,
    sidetone: String,
    eq: String,
    output: String,
    input: String,
    yeti_mute: String,
    scarlett_48v: String,
    scarlett_monitor: String,
    scarlett_air: String,
    agents_mute: String,
}

impl SceneDraft {
    fn from_scene(s: &Scene) -> Self {
        let opt_b = |b: Option<bool>| match b {
            Some(true) => "on".to_string(),
            Some(false) => "off".to_string(),
            None => String::new(),
        };
        Self {
            name: s.name.clone(),
            description: s.description.clone().unwrap_or_default(),
            lights: s.lights.clone().unwrap_or_default(),
            mat: s.mat.clone().unwrap_or_default(),
            camera: s.camera.clone().unwrap_or_default(),
            sidetone: s
                .headset_sidetone
                .map(|v| v.to_string())
                .unwrap_or_default(),
            eq: s.headset_eq.map(|v| v.to_string()).unwrap_or_default(),
            output: s.output.clone().unwrap_or_default(),
            input: s.input.clone().unwrap_or_default(),
            yeti_mute: opt_b(s.yeti_mute),
            scarlett_48v: opt_b(s.scarlett_phantom),
            scarlett_monitor: opt_b(s.scarlett_direct_monitor),
            scarlett_air: s.scarlett_air.clone().unwrap_or_default(),
            agents_mute: opt_b(s.agents_mute),
        }
    }

    fn to_scene(&self) -> Result<Scene, String> {
        let opt_s = |v: &str| {
            let t = v.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        let opt_b = |label: &str, v: &str| -> Result<Option<bool>, String> {
            match v.trim().to_ascii_lowercase().as_str() {
                "" => Ok(None),
                "on" | "true" | "1" | "yes" => Ok(Some(true)),
                "off" | "false" | "0" | "no" => Ok(Some(false)),
                other => Err(format!("{label}: use on, off, or blank (not `{other}`)")),
            }
        };
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Scene name is required".into());
        }
        let headset_sidetone = opt_s(&self.sidetone)
            .map(|v| {
                v.parse::<u8>()
                    .map_err(|_| "Headset sidetone must be 0 to 128".to_string())
            })
            .transpose()?;
        let headset_eq = opt_s(&self.eq)
            .map(|v| {
                v.parse::<u8>()
                    .map_err(|_| "Headset EQ must be 0 to 3".to_string())
            })
            .transpose()?;
        Ok(Scene {
            name: name.to_string(),
            description: opt_s(&self.description),
            lights: opt_s(&self.lights),
            mat: opt_s(&self.mat),
            headset_sidetone,
            headset_eq,
            camera: opt_s(&self.camera),
            output: opt_s(&self.output),
            input: opt_s(&self.input),
            yeti_mute: opt_b("Yeti mute", &self.yeti_mute)?,
            scarlett_phantom: opt_b("Scarlett 48V", &self.scarlett_48v)?,
            scarlett_direct_monitor: opt_b("Scarlett monitor", &self.scarlett_monitor)?,
            scarlett_air: opt_s(&self.scarlett_air),
            agents_mute: opt_b("Agents ws 10", &self.agents_mute)?,
        })
    }
}

pub struct StudioWindow {
    pub window: gtk::ApplicationWindow,
    send: SendFn,
    snap: RefCell<Option<Snapshot>>,
    cfg: RefCell<coupler_core::config::Config>,
    view: Cell<StudioView>,
    shooting: Cell<bool>,
    open_flag: Arc<AtomicBool>,
    status_chip: gtk::Label,
    mat_chip: gtk::Label,
    tab_buttons: RefCell<Vec<(StudioView, gtk::Button)>>,
    body: gtk::Box,
    notice_lbl: gtk::Label,
    rendered_sig: RefCell<String>,
    battery_history: RefCell<HashMap<String, Vec<BatteryPoint>>>,
    history_loaded: Cell<bool>,
    draft: RefCell<SceneDraft>,
    cam_preset_name: RefCell<String>,
}

impl StudioWindow {
    pub fn new(
        app: &gtk::Application,
        send: SendFn,
        cfg: coupler_core::config::Config,
    ) -> Rc<StudioWindow> {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Coupler - Desk Rig Studio")
            .default_width(1100)
            .default_height(740)
            .hide_on_close(true)
            .build();
        window.add_css_class("studio-window");
        bar_anchor::look::install(
            &window,
            "coupler",
            APP_CSS,
            Some(coupler_core::paths::style_file()),
        );
        bar_anchor::look::set_font(cfg.theme.font.as_deref());

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("studio-root");

        // Top rail.
        let topbar = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        topbar.add_css_class("k-rail");
        topbar.add_css_class("studio-topbar");
        let brand = gtk::Label::new(Some("COUPLER"));
        brand.add_css_class("studio-brand");
        let status_chip = kit::badge("waiting", Some(Status::Idle));
        let tab_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tab_bar.add_css_class("studio-tabs");
        tab_bar.set_hexpand(true);
        tab_bar.set_halign(gtk::Align::Center);
        let mat_chip = kit::badge("Mat: open", Some(Status::Frost));
        topbar.append(&brand);
        topbar.append(&status_chip);
        topbar.append(&tab_bar);
        topbar.append(&mat_chip);

        let notice_lbl = gtk::Label::new(None);
        notice_lbl.set_halign(gtk::Align::Start);
        notice_lbl.add_css_class("studio-notice");
        notice_lbl.set_visible(false);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.add_css_class("studio-body");
        body.set_hexpand(true);
        body.set_vexpand(true);
        let (scroll_overlay, _scroller) = kit::scroll_body(&body);
        scroll_overlay.set_vexpand(true);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.add_css_class("k-rail");
        footer.add_css_class("studio-footer");
        footer.append(&kit::footer_hints(&[
            ("1-4", "view"),
            ("Tab", "next view"),
            ("l", "toggle lights"),
            ("Esc", "close"),
        ]));

        root.append(&topbar);
        root.append(&notice_lbl);
        root.append(&scroll_overlay);
        root.append(&footer);
        window.set_child(Some(&root));

        let st = Rc::new(StudioWindow {
            window,
            send,
            snap: RefCell::new(None),
            cfg: RefCell::new(cfg),
            view: Cell::new(StudioView::Rig),
            shooting: Cell::new(false),
            open_flag: Arc::new(AtomicBool::new(false)),
            status_chip,
            mat_chip,
            tab_buttons: RefCell::new(Vec::new()),
            body,
            notice_lbl,
            rendered_sig: RefCell::new(String::new()),
            battery_history: RefCell::new(HashMap::new()),
            history_loaded: Cell::new(false),
            draft: RefCell::new(SceneDraft::default()),
            cam_preset_name: RefCell::new(String::new()),
        });

        for v in StudioView::ALL {
            let b = gtk::Button::with_label(v.label());
            b.add_css_class("studio-tab");
            b.set_focus_on_click(false);
            let w = Rc::downgrade(&st);
            b.connect_clicked(move |_| {
                if let Some(s) = w.upgrade() {
                    s.set_view(v);
                }
            });
            tab_bar.append(&b);
            st.tab_buttons.borrow_mut().push((v, b));
        }

        let w = Rc::downgrade(&st);
        st.window.connect_close_request(move |win| {
            if let Some(s) = w.upgrade() {
                s.open_flag.store(false, Ordering::Relaxed);
            }
            win.set_visible(false);
            glib::Propagation::Stop
        });

        let w = Rc::downgrade(&st);
        keys::attach(&st.window, move |press| {
            let Some(s) = w.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if let Some(nav) = press.nav(NavKeys {
                tabs: StudioView::ALL.len(),
                filter: false,
                nested: false,
                typing: press.in_entry,
            }) {
                match nav {
                    Nav::Close | Nav::Back => s.hide(),
                    Nav::Tab(i) => {
                        if let Some(v) = StudioView::ALL.get(i).copied() {
                            s.set_view(v);
                        }
                    }
                    Nav::NextTab => s.step_view(1),
                    Nav::PrevTab => s.step_view(-1),
                    Nav::Filter => {}
                }
                return glib::Propagation::Stop;
            }
            if press.in_entry {
                return glib::Propagation::Proceed;
            }
            if press.key == gdk::Key::l && press.fresh {
                (s.send)(
                    Request::Light {
                        action: LightAction::Toggle,
                    },
                    None,
                );
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

        st
    }

    pub fn is_open(&self) -> bool {
        self.open_flag.load(Ordering::Relaxed)
    }

    pub fn set_config(self: &Rc<Self>, cfg: coupler_core::config::Config) {
        *self.cfg.borrow_mut() = cfg;
        self.rendered_sig.borrow_mut().clear();
        if self.is_open() {
            self.render();
        }
    }

    pub fn set_battery_history(self: &Rc<Self>, hist: HashMap<String, Vec<BatteryPoint>>) {
        *self.battery_history.borrow_mut() = hist;
        self.history_loaded.set(true);
        self.rendered_sig.borrow_mut().clear();
        if self.is_open() || self.shooting.get() {
            self.render();
        }
    }

    pub fn flash(&self, msg: &str, tone: Tone) {
        self.notice_lbl.set_text(msg);
        set_class(&self.notice_lbl, "error", tone == Tone::Error);
        self.notice_lbl.set_visible(!msg.is_empty());
        let w = self.notice_lbl.downgrade();
        glib::timeout_add_local_once(tone.lasts(), move || {
            if let Some(l) = w.upgrade() {
                l.set_visible(false);
            }
        });
    }

    pub fn open(self: &Rc<Self>, view: Option<StudioView>) {
        if let Some(v) = view {
            self.view.set(v);
        }
        self.open_flag.store(true, Ordering::Relaxed);
        self.window.present();
        self.maybe_load_battery_history();
        self.rendered_sig.borrow_mut().clear();
        self.render();
    }

    pub fn hide(&self) {
        self.open_flag.store(false, Ordering::Relaxed);
        self.window.set_visible(false);
    }

    pub fn set_view(self: &Rc<Self>, v: StudioView) {
        self.view.set(v);
        if v == StudioView::Devices {
            self.maybe_load_battery_history();
        }
        self.rendered_sig.borrow_mut().clear();
        self.render();
    }

    fn step_view(self: &Rc<Self>, delta: isize) {
        let len = StudioView::ALL.len() as isize;
        let idx = StudioView::ALL
            .iter()
            .position(|v| *v == self.view.get())
            .unwrap_or(0) as isize;
        let next = (idx + delta).rem_euclid(len) as usize;
        self.set_view(StudioView::ALL[next]);
    }

    pub fn load(self: &Rc<Self>, s: Snapshot) {
        *self.snap.borrow_mut() = Some(s);
        if self.is_open() || self.shooting.get() {
            self.render();
        }
    }

    /// Reads battery readings off the GTK thread once when Devices & Battery opens.
    fn maybe_load_battery_history(self: &Rc<Self>) {
        if self.shooting.get() || self.history_loaded.replace(true) {
            return;
        }
        let ids: Vec<String> = self
            .snap
            .borrow()
            .as_ref()
            .map(|s| {
                s.devices
                    .iter()
                    .filter(|d| d.kind != Kind::Lights)
                    .map(|d| d.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        if ids.is_empty() {
            self.history_loaded.set(false);
            return;
        }
        let (tx, rx) = async_channel::bounded::<HashMap<String, Vec<BatteryPoint>>>(1);
        std::thread::spawn(move || {
            let mut out = HashMap::new();
            let since = coupler_core::now_ms().saturating_sub(14 * 86_400_000);
            if let Ok(Some(store)) =
                coupler_core::store::Store::open_read(&coupler_core::paths::db_file())
            {
                for id in ids {
                    if let Ok(rows) = store.readings(&id, since) {
                        let pts: Vec<BatteryPoint> = rows
                            .into_iter()
                            .map(|r| BatteryPoint {
                                at: r.at,
                                percent: r.percent,
                            })
                            .collect();
                        if !pts.is_empty() {
                            out.insert(id, pts);
                        }
                    }
                }
            }
            let _ = tx.send_blocking(out);
        });
        let w = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let Ok(map) = rx.recv().await
                && let Some(st) = w.upgrade()
            {
                *st.battery_history.borrow_mut() = map;
                st.rendered_sig.borrow_mut().clear();
                if st.is_open() {
                    st.render();
                }
            }
        });
    }

    pub fn shoot(
        self: &Rc<Self>,
        view: StudioView,
        path: std::path::PathBuf,
        app: gtk::Application,
    ) {
        self.shooting.set(true);
        self.view.set(view);
        self.open_flag.store(true, Ordering::Relaxed);
        self.rendered_sig.borrow_mut().clear();
        self.render();
        self.window.set_visible(true);
        self.window.present();
        let win = self.window.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(260), move || {
            let paintable = gtk::WidgetPaintable::new(Some(&win));
            let w = win.width().max(1024);
            let h = win.height().max(700);
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, w as f64, h as f64);
            if let Some(node) = snapshot.to_node()
                && let Some(renderer) = win.renderer()
            {
                let rect = gtk::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
                let tex = renderer.render_texture(node, Some(&rect));
                let _ = tex.save_to_png(&path);
                eprintln!("{} {}x{}", path.display(), w, h);
            }
            app.quit();
        });
    }

    fn update_header(&self, s: &Snapshot) {
        for (v, b) in self.tab_buttons.borrow().iter() {
            set_class(b, "active", *v == self.view.get());
        }
        let (st, label) = match s.level {
            Level::Red => (Status::Stop, "low battery"),
            Level::Amber => (Status::Caution, "attention"),
            Level::Frost => (Status::Frost, "charging"),
            Level::Quiet => (Status::Go, "all good"),
        };
        let connected = s
            .devices
            .iter()
            .filter(|d| d.connected && d.kind != Kind::Lights)
            .count();
        let all_tones = [
            "k-go",
            "k-caution",
            "k-burn",
            "k-stop",
            "k-frost",
            "k-violet",
            "k-idle",
            "k-plain",
        ];
        self.status_chip
            .set_text(&format!("{connected} connected \u{b7} {label}"));
        for c in all_tones {
            self.status_chip.remove_css_class(c);
        }
        self.status_chip.add_css_class(kit::tone_class(Some(st)));

        let (mat_tone, _) = Self::mat_status(s.mat.mode, &s.mat.reason);
        let mat_text = if s.mat.permission_error.is_some() {
            "Mat: udev needed".into()
        } else if !s.mat.present {
            "Mat: unplugged".into()
        } else {
            format!("Mat: {}", s.mat.reason)
        };
        self.mat_chip.set_text(&mat_text);
        for c in all_tones {
            self.mat_chip.remove_css_class(c);
        }
        self.mat_chip
            .add_css_class(kit::tone_class(mat_tone.or(Some(Status::Idle))));
    }

    fn mat_status(mode: MatMode, reason: &str) -> (Option<Status>, Emphasis) {
        match mode {
            MatMode::Off => (None, Emphasis::Quiet),
            _ if reason.contains("on air") => (Some(Status::Stop), Emphasis::Tint),
            MatMode::Solid => (Some(Status::Caution), Emphasis::Outline),
            MatMode::Auto => (Some(Status::Frost), Emphasis::Outline),
        }
    }

    fn render(self: &Rc<Self>) {
        let snap = self.snap.borrow().clone();
        let Some(s) = snap else {
            return;
        };
        self.update_header(&s);
        let sig = format!(
            "{:?}|{:?}|{}|{}",
            self.view.get(),
            s,
            self.battery_history.borrow().len(),
            self.draft.borrow().name
        );
        if *self.rendered_sig.borrow() == sig {
            return;
        }
        *self.rendered_sig.borrow_mut() = sig;
        widgets::clear(&self.body);
        match self.view.get() {
            StudioView::Rig => self.build_rig(&s),
            StudioView::Scenes => self.build_scenes(&s),
            StudioView::Devices => self.build_devices(&s),
            StudioView::Camera => self.build_camera_and_mat(&s),
        }
    }

    fn build_rig(self: &Rc<Self>, s: &Snapshot) {
        // Trigger strip.
        let trig_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let trig_kicker = gtk::Label::new(Some("SIGNALS"));
        trig_kicker.add_css_class("k-kicker");
        trig_kicker.set_valign(gtk::Align::Center);
        trig_kicker.set_ellipsize(gtk::pango::EllipsizeMode::None);
        trig_row.append(&trig_kicker);
        if s.active_triggers.is_empty() {
            trig_row.append(&kit::badge("open / no active signals", Some(Status::Frost)));
        } else {
            for t in &s.active_triggers {
                let st = if t.contains("mic") || t.contains("on-air") {
                    Status::Stop
                } else if t.contains("away") {
                    Status::Idle
                } else {
                    Status::Caution
                };
                trig_row.append(&kit::badge(t, Some(st)));
            }
        }
        self.body.append(&trig_row);

        let cols = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        cols.set_homogeneous(true);
        cols.set_hexpand(true);

        // Col 1: Devices & Key Lights
        let c1 = gtk::Box::new(gtk::Orientation::Vertical, 10);
        c1.append(&kit::section_kicker("DEVICES & KEY LIGHTS"));
        let dev_card = kit::card(None, Emphasis::Quiet);
        for d in s.devices.iter().filter(|d| d.kind != Kind::Lights).take(5) {
            let pct = d
                .battery_percent
                .map(|p| format!("{p}%"))
                .unwrap_or_else(|| {
                    if d.connected {
                        "on".into()
                    } else {
                        "off".into()
                    }
                });
            let badges: Vec<gtk::Widget> = if d.charging == Some(true) {
                vec![kit::badge("charging", Some(Status::Frost)).upcast()]
            } else if d.connected {
                vec![]
            } else {
                vec![kit::badge("offline", Some(Status::Idle)).upcast()]
            };
            let lead = kit::label(d.kind.glyph(), &["studio-glyph"]);
            dev_card.append(&kit::list_row(
                Some(lead.upcast_ref()),
                &d.name,
                &pct,
                badges,
                None,
                None,
                None,
                None,
            ));
        }
        c1.append(&dev_card);

        let light_card = kit::card(
            s.lights.on.then_some(Status::Caution),
            if s.lights.on {
                Emphasis::Outline
            } else {
                Emphasis::Quiet
            },
        );
        let lh = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let ltitle = kit::label("KEY LIGHTS", &["k-kicker"]);
        ltitle.set_hexpand(true);
        lh.append(&ltitle);
        lh.append(&kit::badge(
            if s.lights.on { "ON" } else { "OFF" },
            Some(if s.lights.on {
                Status::Caution
            } else {
                Status::Idle
            }),
        ));
        light_card.append(&lh);
        let lsub = format!(
            "{}/{} reachable{}",
            s.lights.reachable,
            s.lights.configured,
            s.lights
                .preset
                .as_deref()
                .map(|p| format!(" \u{b7} {p}"))
                .unwrap_or_default()
        );
        light_card.append(&kit::label(&lsub, &["dim", "studio-meta"]));
        let lbtn = gtk::Button::with_label(if s.lights.on { "Turn off" } else { "Turn on" });
        lbtn.add_css_class("flat-chip");
        let send = self.send.clone();
        lbtn.connect_clicked(move |_| {
            send(
                Request::Light {
                    action: LightAction::Toggle,
                },
                None,
            );
        });
        light_card.append(&lbtn);
        c1.append(&light_card);

        // Col 2: Doorway Mat & Camera
        let c2 = gtk::Box::new(gtk::Orientation::Vertical, 10);
        c2.append(&kit::section_kicker("DOORWAY MAT & CAMERA"));
        let (mat_tone, mat_emph) = Self::mat_status(s.mat.mode, &s.mat.reason);
        let mat_card = kit::card(mat_tone, mat_emph);
        mat_card.append(&self.mat_preview(
            s.mat.zones,
            s.mat.brightness,
            s.mat.zone_brightness,
            s.mat.mode,
            108,
        ));
        let mh = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let mn = kit::label(&s.mat.name, &["bright"]);
        mn.set_hexpand(true);
        mh.append(&mn);
        mh.append(&kit::badge(&s.mat.reason, mat_tone.or(Some(Status::Idle))));
        mat_card.append(&mh);
        mat_card.append(&self.mat_quick_chips());
        c2.append(&mat_card);

        let cam_card = kit::card(
            s.camera.present.then_some(Status::Frost),
            if s.camera.present {
                Emphasis::Outline
            } else {
                Emphasis::Quiet
            },
        );
        let ch = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let cn = kit::label(&s.camera.name, &["bright"]);
        cn.set_hexpand(true);
        ch.append(&cn);
        ch.append(&kit::badge(
            s.camera
                .active_preset
                .as_deref()
                .unwrap_or(if s.camera.present { "live" } else { "absent" }),
            Some(if s.camera.present {
                Status::Go
            } else {
                Status::Idle
            }),
        ));
        cam_card.append(&ch);
        let cam_sub = match &s.camera.device {
            Some(d) => format!("{d} \u{b7} {} controls", s.camera.controls.len()),
            None => s
                .camera
                .error
                .clone()
                .unwrap_or_else(|| "No V4L2 camera found".into()),
        };
        cam_card.append(&kit::label(&cam_sub, &["dim", "studio-meta"]));
        if !s.camera.presets.is_empty() {
            let wrap = kit::WrapBox::new(6, 6);
            for p in &s.camera.presets {
                let b = gtk::Button::with_label(&p.name);
                b.add_css_class("flat-chip");
                set_class(
                    &b,
                    "active",
                    s.camera.active_preset.as_deref() == Some(p.name.as_str()),
                );
                let send = self.send.clone();
                let name = p.name.clone();
                b.connect_clicked(move |_| {
                    send(
                        Request::Camera {
                            action: CameraAction::Preset(name.clone()),
                        },
                        None,
                    );
                });
                wrap.append(&b);
            }
            cam_card.append(&wrap);
        }
        c2.append(&cam_card);

        // Col 3: Desk Scenes
        let c3 = gtk::Box::new(gtk::Orientation::Vertical, 10);
        c3.append(&kit::section_kicker("DESK SCENES"));
        if s.scenes.is_empty() {
            let empty = kit::card(None, Emphasis::Quiet);
            empty.append(&widgets::empty(
                "No scenes yet. Add [[scene]] entries in config.toml or open Scenes.",
            ));
            c3.append(&empty);
        } else {
            for sc in &s.scenes {
                let active = s.active_scene.as_deref() == Some(sc.name.as_str());
                let card = kit::card(
                    active.then_some(Status::Frost),
                    if active {
                        Emphasis::Selected
                    } else {
                        Emphasis::Quiet
                    },
                );
                let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let title = kit::label(&sc.name, &["bright", "studio-card-title"]);
                title.set_hexpand(true);
                head.append(&title);
                if active {
                    head.append(&kit::badge("active", Some(Status::Frost)));
                }
                let run = gtk::Button::with_label("Run");
                run.add_css_class("flat-chip");
                let send = self.send.clone();
                let name = sc.name.clone();
                run.connect_clicked(move |_| {
                    send(Request::Scene { name: name.clone() }, None);
                });
                head.append(&run);
                card.append(&head);
                if let Some(desc) = &sc.description {
                    card.append(&kit::label(desc, &["studio-meta"]));
                }
                if !sc.summary.is_empty() {
                    card.append(&kit::label(&sc.summary, &["dim", "studio-meta"]));
                }
                c3.append(&card);
            }
        }

        cols.append(&c1);
        cols.append(&c2);
        cols.append(&c3);
        self.body.append(&cols);
    }

    fn build_scenes(self: &Rc<Self>, s: &Snapshot) {
        let split = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        split.set_hexpand(true);

        // Left: Scene list + last step results
        let left = gtk::Box::new(gtk::Orientation::Vertical, 10);
        left.set_hexpand(true);
        left.append(&kit::section_kicker("CONFIGURED SCENES"));
        let full_scenes = self.cfg.borrow().scene.clone();
        if s.scenes.is_empty() {
            left.append(&widgets::empty("No desk scenes configured yet."));
        }
        for info in &s.scenes {
            let active = s.active_scene.as_deref() == Some(info.name.as_str());
            let card = kit::card(
                active.then_some(Status::Frost),
                if active {
                    Emphasis::Selected
                } else {
                    Emphasis::Quiet
                },
            );
            let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let title = kit::label(&info.name, &["bright", "studio-card-title"]);
            title.set_hexpand(true);
            head.append(&title);
            let run = gtk::Button::with_label("Run");
            run.add_css_class("flat-chip");
            let send = self.send.clone();
            let name = info.name.clone();
            run.connect_clicked(move |_| {
                send(Request::Scene { name: name.clone() }, None);
            });
            head.append(&run);

            let edit = gtk::Button::with_label("Edit");
            edit.add_css_class("flat-chip");
            let w = Rc::downgrade(self);
            let match_scene = full_scenes.iter().find(|x| x.name == info.name).cloned();
            edit.connect_clicked(move |_| {
                if let Some(st) = w.upgrade() {
                    if let Some(sc) = &match_scene {
                        *st.draft.borrow_mut() = SceneDraft::from_scene(sc);
                    }
                    st.rendered_sig.borrow_mut().clear();
                    st.render();
                }
            });
            head.append(&edit);

            let del = gtk::Button::with_label("Delete");
            del.add_css_class("flat-chip");
            let send = self.send.clone();
            let dname = info.name.clone();
            del.connect_clicked(move |_| {
                send(
                    Request::DeleteScene {
                        name: dname.clone(),
                    },
                    None,
                );
            });
            head.append(&del);

            card.append(&head);
            if let Some(desc) = &info.description {
                card.append(&kit::label(desc, &["studio-meta"]));
            }
            card.append(&kit::label(&info.summary, &["dim", "studio-meta"]));
            left.append(&card);
        }

        if !s.scene_results.is_empty() {
            left.append(&kit::section_kicker("LAST SCENE RUN"));
            let res_card = kit::card(None, Emphasis::Quiet);
            for r in &s.scene_results {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                row.append(&kit::badge(
                    if r.ok { "ok" } else { "err" },
                    Some(if r.ok { Status::Go } else { Status::Stop }),
                ));
                row.append(&kit::label(&r.step, &["bright", "studio-meta"]));
                let det = kit::label(&r.detail, &["dim", "studio-meta"]);
                det.set_hexpand(true);
                row.append(&det);
                res_card.append(&row);
            }
            left.append(&res_card);
        }

        // Right: Scene editor
        let right = gtk::Box::new(gtk::Orientation::Vertical, 10);
        right.set_size_request(380, -1);
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let kicker = kit::section_kicker("SCENE EDITOR");
        kicker.set_hexpand(true);
        head.append(&kicker);
        let new_btn = gtk::Button::with_label("New");
        new_btn.add_css_class("flat-chip");
        let w = Rc::downgrade(self);
        new_btn.connect_clicked(move |_| {
            if let Some(st) = w.upgrade() {
                *st.draft.borrow_mut() = SceneDraft::default();
                st.rendered_sig.borrow_mut().clear();
                st.render();
            }
        });
        head.append(&new_btn);
        right.append(&head);

        let editor = kit::card(None, Emphasis::Quiet);
        let draft = self.draft.borrow().clone();
        let make_field = |label_txt: &str, val: &str, placeholder: &str, write: FieldWrite| {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let lbl = gtk::Label::new(Some(label_txt));
            lbl.set_width_chars(15);
            lbl.set_xalign(0.0);
            lbl.add_css_class("studio-meta");
            lbl.add_css_class("dim");
            let entry = gtk::Entry::new();
            entry.set_hexpand(true);
            entry.set_text(val);
            entry.set_placeholder_text(Some(placeholder));
            entry.add_css_class("studio-entry");
            let w = Rc::downgrade(self);
            entry.connect_changed(move |e| {
                if let Some(st) = w.upgrade() {
                    let mut d = st.draft.borrow_mut();
                    write(&mut d, e.text().to_string());
                }
            });
            row.append(&lbl);
            row.append(&entry);
            editor.append(&row);
        };

        make_field("Name", &draft.name, "call", Box::new(|d, v| d.name = v));
        make_field(
            "Description",
            &draft.description,
            "Live call setup",
            Box::new(|d, v| d.description = v),
        );
        make_field(
            "Lights",
            &draft.lights,
            "camera or off",
            Box::new(|d, v| d.lights = v),
        );
        make_field(
            "Mat",
            &draft.mat,
            "auto, off, crimson",
            Box::new(|d, v| d.mat = v),
        );
        make_field(
            "Camera preset",
            &draft.camera,
            "call",
            Box::new(|d, v| d.camera = v),
        );
        make_field(
            "Sidetone",
            &draft.sidetone,
            "0 to 128",
            Box::new(|d, v| d.sidetone = v),
        );
        make_field("EQ slot", &draft.eq, "0 to 3", Box::new(|d, v| d.eq = v));
        make_field(
            "Points output",
            &draft.output,
            "arctis",
            Box::new(|d, v| d.output = v),
        );
        make_field(
            "Points input",
            &draft.input,
            "yeti",
            Box::new(|d, v| d.input = v),
        );
        make_field(
            "Yeti mute",
            &draft.yeti_mute,
            "on / off",
            Box::new(|d, v| d.yeti_mute = v),
        );
        make_field(
            "Scarlett 48V",
            &draft.scarlett_48v,
            "on / off",
            Box::new(|d, v| d.scarlett_48v = v),
        );
        make_field(
            "Scarlett mon",
            &draft.scarlett_monitor,
            "on / off",
            Box::new(|d, v| d.scarlett_monitor = v),
        );
        make_field(
            "Scarlett Air",
            &draft.scarlett_air,
            "off / presence",
            Box::new(|d, v| d.scarlett_air = v),
        );
        make_field(
            "Agents ws 10",
            &draft.agents_mute,
            "on / off",
            Box::new(|d, v| d.agents_mute = v),
        );

        let save = gtk::Button::with_label("Save scene");
        save.add_css_class("flat-chip");
        let w = Rc::downgrade(self);
        save.connect_clicked(move |_| {
            let Some(st) = w.upgrade() else { return };
            match st.draft.borrow().to_scene() {
                Ok(scene) => (st.send)(Request::SaveScene { scene }, None),
                Err(e) => st.flash(&e, Tone::Error),
            }
        });
        editor.append(&save);
        right.append(&editor);

        split.append(&left);
        split.append(&right);
        self.body.append(&split);
    }

    fn build_devices(self: &Rc<Self>, s: &Snapshot) {
        self.body
            .append(&kit::section_kicker("DEVICES & BATTERY DRAIN HISTORY"));
        let hist = self.battery_history.borrow();
        let grid = gtk::Box::new(gtk::Orientation::Vertical, 10);
        for d in s.devices.iter().filter(|d| d.kind != Kind::Lights) {
            let (tone, emph) = match d.level(&s.thresholds) {
                Level::Red => (Some(Status::Stop), Emphasis::Tint),
                Level::Amber => (Some(Status::Caution), Emphasis::Outline),
                Level::Frost => (Some(Status::Frost), Emphasis::Outline),
                Level::Quiet => (None, Emphasis::Quiet),
            };
            let card = kit::card(tone, emph);
            let head = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            head.append(&kit::label(d.kind.glyph(), &["studio-glyph"]));
            let title = kit::label(&d.name, &["bright", "studio-card-title"]);
            title.set_hexpand(true);
            head.append(&title);
            if let Some(p) = d.battery_percent {
                head.append(&kit::badge(
                    &format!("{p}%"),
                    Some(match d.level(&s.thresholds) {
                        Level::Red => Status::Stop,
                        Level::Amber => Status::Caution,
                        Level::Frost => Status::Frost,
                        Level::Quiet => Status::Go,
                    }),
                ));
            }
            if let Some(t) = d.transport {
                head.append(&kit::badge(t.label(), None));
            }
            if let Some(r) = d.link_role {
                head.append(&kit::badge(r.label(), None));
            }
            if d.address.is_some() {
                let on = d.bt_connected.unwrap_or(d.connected);
                let btn = gtk::Button::with_label(if on { "Disconnect" } else { "Connect" });
                btn.add_css_class("flat-chip");
                let send = self.send.clone();
                let id = d.id.clone();
                btn.connect_clicked(move |_| {
                    let req = if on {
                        Request::Disconnect { id: id.clone() }
                    } else {
                        Request::Connect { id: id.clone() }
                    };
                    send(req, None);
                });
                head.append(&btn);
            }
            card.append(&head);

            let mut meta = vec![d.id.clone()];
            if let Some(w) = d.left_words() {
                meta.push(w);
            }
            if let Some(wear) = d.wear_percent {
                meta.push(format!("wear +{wear}%"));
            }
            if let Some(rssi) = d.rssi {
                meta.push(format!("{rssi} dBm"));
            }
            card.append(&kit::label(&meta.join(" \u{b7} "), &["dim", "studio-meta"]));

            if let Some(pts) = hist.get(&d.id)
                && pts.len() >= 2
            {
                card.append(&self.battery_chart(pts, d));
            } else if d.battery_percent.is_some() {
                card.append(&kit::label(
                    "Not enough battery history yet for a drain curve.",
                    &["dim", "studio-meta"],
                ));
            }
            grid.append(&card);
        }
        if !s.phones.phones.is_empty() || s.phones.adb_mismatch.is_some() {
            grid.append(&kit::section_kicker("ANDROID PHONES"));
            if let Some(m) = &s.phones.adb_mismatch {
                let card = kit::card(Some(Status::Caution), Emphasis::Tint);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let msg = kit::label(
                    &format!("adb port 5037 runs {}, expected {}", m.running, m.expected),
                    &["bright", "studio-meta"],
                );
                msg.set_hexpand(true);
                msg.set_wrap(true);
                row.append(&msg);
                let btn = gtk::Button::with_label("Restart SDK adb");
                btn.add_css_class("flat-chip");
                let send = self.send.clone();
                btn.connect_clicked(move |_| {
                    send(Request::PhoneRestartAdb, None);
                });
                row.append(&btn);
                card.append(&row);
                grid.append(&card);
            }
            for p in &s.phones.phones {
                use coupler_core::phones::PhoneState;
                let (tone, emph) = match p.state {
                    PhoneState::Unauthorized | PhoneState::Offline => {
                        (Some(Status::Caution), Emphasis::Outline)
                    }
                    _ => (None, Emphasis::Quiet),
                };
                let card = kit::card(tone, emph);
                let head = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                head.append(&kit::label("\u{f011c}", &["studio-glyph"]));
                let title = kit::label(&p.name, &["bright", "studio-card-title"]);
                title.set_hexpand(true);
                head.append(&title);
                if let Some(pct) = p.battery_percent {
                    let batt_status = if p.charging == Some(true) {
                        Status::Frost
                    } else if pct <= s.thresholds.red {
                        Status::Stop
                    } else if pct <= s.thresholds.amber {
                        Status::Caution
                    } else {
                        Status::Go
                    };
                    head.append(&kit::badge(&format!("{pct}%"), Some(batt_status)));
                }
                head.append(&kit::badge(
                    if p.state == PhoneState::Missing && p.wireless_hint {
                        "unreachable"
                    } else {
                        p.state.as_str()
                    },
                    match p.state {
                        PhoneState::Ready => Some(Status::Go),
                        PhoneState::Unauthorized | PhoneState::Offline => Some(Status::Caution),
                        _ => None,
                    },
                ));
                if let Some(lease) = &p.locked_by {
                    head.append(&kit::badge(&format!("held: {}", lease.holder), None));
                }
                if p.reachable && s.phones.scrcpy_available {
                    let btn = gtk::Button::with_label("Mirror");
                    btn.add_css_class("flat-chip");
                    let send = self.send.clone();
                    let id = p.id.clone();
                    btn.connect_clicked(move |_| {
                        send(
                            Request::PhoneMirror {
                                target: Some(id.clone()),
                                session: coupler_core::protocol::Session::current(),
                            },
                            None,
                        );
                    });
                    head.append(&btn);
                }
                card.append(&head);
                let mut meta = vec![p.serial.clone()];
                let tr = p.transport.label();
                if !tr.is_empty() {
                    meta.push(tr.into());
                }
                if let Some(ver) = &p.android_version {
                    meta.push(format!("Android {ver}"));
                }
                if let Some(sc) = p.screen {
                    meta.push(sc.label().into());
                }
                card.append(&kit::label(&meta.join(" \u{b7} "), &["dim", "studio-meta"]));
                if let Some(hint) = &p.action_needed {
                    let hl = kit::label(hint, &["dim", "studio-meta"]);
                    hl.set_wrap(true);
                    hl.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                    card.append(&hl);
                }
                grid.append(&card);
            }
        }
        self.body.append(&grid);
    }

    fn battery_chart(&self, pts: &[BatteryPoint], d: &Device) -> gtk::DrawingArea {
        let da = gtk::DrawingArea::new();
        da.set_content_height(92);
        da.set_hexpand(true);
        let pts = pts.to_vec();
        let level = d.level(
            &self
                .snap
                .borrow()
                .as_ref()
                .map(|s| s.thresholds)
                .unwrap_or_default(),
        );
        da.set_draw_func(move |w, cr, width, height| {
            let ink = Ink::of(w);
            let wf = width as f64;
            let hf = height as f64;
            let (pad_l, pad_r, pad_t, pad_b) = (36.0, 12.0, 10.0, 18.0);
            let cw = (wf - pad_l - pad_r).max(1.0);
            let ch = (hf - pad_t - pad_b).max(1.0);

            // Subtle well background.
            cr.set_source_rgb(ink.well.0, ink.well.1, ink.well.2);
            cr.rectangle(0.0, 0.0, wf, hf);
            let _ = cr.fill();

            // Gridlines at 0%, 50%, 100%.
            cr.set_line_width(1.0);
            cr.set_font_size(10.0);
            for pct in [0u8, 50, 100] {
                let y = pad_t + ch * (1.0 - pct as f64 / 100.0);
                cr.set_source_rgba(ink.border.0, ink.border.1, ink.border.2, 0.55);
                cr.move_to(pad_l, y);
                cr.line_to(wf - pad_r, y);
                let _ = cr.stroke();
                cr.set_source_rgb(ink.dim.0, ink.dim.1, ink.dim.2);
                cr.move_to(4.0, y + 3.5);
                let _ = cr.show_text(&format!("{pct}%"));
            }

            let t0 = pts.first().map(|p| p.at).unwrap_or(0) as f64;
            let t1 = pts.last().map(|p| p.at).unwrap_or(1) as f64;
            let span = (t1 - t0).max(1.0);
            let stroke = match level {
                Level::Red => ink.stop,
                Level::Amber => ink.caution,
                Level::Frost => ink.frost,
                Level::Quiet => ink.accent,
            };

            // Area fill.
            cr.new_path();
            for (i, p) in pts.iter().enumerate() {
                let x = pad_l + cw * ((p.at as f64 - t0) / span);
                let y = pad_t + ch * (1.0 - p.percent.min(100) as f64 / 100.0);
                if i == 0 {
                    cr.move_to(x, pad_t + ch);
                    cr.line_to(x, y);
                } else {
                    cr.line_to(x, y);
                }
            }
            if let Some(last) = pts.last() {
                let x = pad_l + cw * ((last.at as f64 - t0) / span);
                cr.line_to(x, pad_t + ch);
            }
            cr.close_path();
            cr.set_source_rgba(stroke.0, stroke.1, stroke.2, 0.14);
            let _ = cr.fill();

            // Line stroke.
            cr.new_path();
            cr.set_line_width(2.0);
            cr.set_source_rgb(stroke.0, stroke.1, stroke.2);
            for (i, p) in pts.iter().enumerate() {
                let x = pad_l + cw * ((p.at as f64 - t0) / span);
                let y = pad_t + ch * (1.0 - p.percent.min(100) as f64 / 100.0);
                if i == 0 {
                    cr.move_to(x, y);
                } else {
                    cr.line_to(x, y);
                }
            }
            let _ = cr.stroke();

            // Latest dot.
            if let Some(last) = pts.last() {
                let x = pad_l + cw * ((last.at as f64 - t0) / span);
                let y = pad_t + ch * (1.0 - last.percent.min(100) as f64 / 100.0);
                cr.arc(x, y, 3.0, 0.0, std::f64::consts::TAU);
                cr.set_source_rgb(stroke.0, stroke.1, stroke.2);
                let _ = cr.fill();
            }
        });
        da
    }

    fn build_camera_and_mat(self: &Rc<Self>, s: &Snapshot) {
        let cols = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        cols.set_hexpand(true);

        // Left: Corsair MM700 RGB doorway mat
        let mat_col = gtk::Box::new(gtk::Orientation::Vertical, 10);
        mat_col.set_hexpand(true);
        mat_col.append(&kit::section_kicker("CORSAIR MM700 RGB DOORWAY MAT"));
        let (mat_tone, mat_emph) = Self::mat_status(s.mat.mode, &s.mat.reason);
        let mat_card = kit::card(mat_tone, mat_emph);
        mat_card.append(&self.mat_preview(
            s.mat.zones,
            s.mat.brightness,
            s.mat.zone_brightness,
            s.mat.mode,
            168,
        ));
        let mh = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = kit::label(&s.mat.name, &["bright", "studio-card-title"]);
        title.set_hexpand(true);
        mh.append(&title);
        mh.append(&kit::badge(&s.mat.reason, mat_tone.or(Some(Status::Idle))));
        mat_card.append(&mh);
        if let Some(err) = &s.mat.permission_error {
            mat_card.append(&kit::label(err, &["stop", "studio-meta"]));
        }
        mat_card.append(&self.mat_quick_chips());

        let bright_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let blbl = kit::label("Brightness", &["dim", "studio-meta"]);
        blbl.set_hexpand(true);
        bright_row.append(&blbl);
        let bval = kit::label(&format!("{}%", s.mat.brightness), &["num", "bright"]);
        bright_row.append(&bval);
        mat_card.append(&bright_row);
        let bscale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 5.0);
        bscale.add_css_class("k-slider");
        bscale.set_value(s.mat.brightness as f64);
        let send = self.send.clone();
        let bval_c = bval.clone();
        bscale.connect_value_changed(move |sc| {
            let v = sc.value().round().clamp(0.0, 100.0) as u8;
            bval_c.set_text(&format!("{v}%"));
            send(
                Request::Mat {
                    action: MatAction::Brightness(v),
                },
                None,
            );
        });
        mat_card.append(&bscale);

        let hex_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some("#RRGGBB or name"));
        entry.add_css_class("studio-entry");
        let apply_hex = gtk::Button::with_label("Set color");
        apply_hex.add_css_class("flat-chip");
        let w = Rc::downgrade(self);
        let e_clone = entry.clone();
        apply_hex.connect_clicked(move |_| {
            let Some(st) = w.upgrade() else { return };
            match mm700::parse_color(&e_clone.text()) {
                Ok(rgb) => (st.send)(
                    Request::Mat {
                        action: if rgb.is_off() {
                            MatAction::Off
                        } else {
                            MatAction::Color(rgb)
                        },
                    },
                    None,
                ),
                Err(e) => st.flash(&e, Tone::Error),
            }
        });
        hex_row.append(&entry);
        hex_row.append(&apply_hex);
        mat_card.append(&hex_row);
        mat_col.append(&mat_card);

        // Right: Cam Link 4K / V4L2 camera controls
        let cam_col = gtk::Box::new(gtk::Orientation::Vertical, 10);
        cam_col.set_hexpand(true);
        cam_col.append(&kit::section_kicker("ELGATO CAM LINK 4K (V4L2)"));
        let cam_card = kit::card(
            s.camera.present.then_some(Status::Frost),
            if s.camera.present {
                Emphasis::Outline
            } else {
                Emphasis::Quiet
            },
        );
        let ch = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let cname = kit::label(&s.camera.name, &["bright", "studio-card-title"]);
        cname.set_hexpand(true);
        ch.append(&cname);
        if s.camera.present {
            let rst = gtk::Button::with_label("Reset defaults");
            rst.add_css_class("flat-chip");
            let send = self.send.clone();
            rst.connect_clicked(move |_| {
                send(
                    Request::Camera {
                        action: CameraAction::Reset,
                    },
                    None,
                );
            });
            ch.append(&rst);
        }
        cam_card.append(&ch);
        if let Some(err) = &s.camera.error {
            cam_card.append(&kit::label(err, &["caution", "studio-meta"]));
        } else if !s.camera.present {
            cam_card.append(&widgets::empty("No V4L2 camera with controls found."));
        } else {
            if !s.camera.presets.is_empty() {
                let wrap = kit::WrapBox::new(6, 6);
                for p in &s.camera.presets {
                    let b = gtk::Button::with_label(&p.name);
                    b.add_css_class("flat-chip");
                    set_class(
                        &b,
                        "active",
                        s.camera.active_preset.as_deref() == Some(p.name.as_str()),
                    );
                    let send = self.send.clone();
                    let name = p.name.clone();
                    b.connect_clicked(move |_| {
                        send(
                            Request::Camera {
                                action: CameraAction::Preset(name.clone()),
                            },
                            None,
                        );
                    });
                    wrap.append(&b);
                }
                cam_card.append(&wrap);
            }
            for c in &s.camera.controls {
                match &c.kind {
                    CameraControlKind::Int { min, max, step, .. } => {
                        let r = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                        let lbl = kit::label(&c.label, &["dim", "studio-meta"]);
                        lbl.set_hexpand(true);
                        r.append(&lbl);
                        let vl = kit::label(&c.value.to_string(), &["num", "bright"]);
                        r.append(&vl);
                        cam_card.append(&r);
                        let sc = gtk::Scale::with_range(
                            gtk::Orientation::Horizontal,
                            *min as f64,
                            *max as f64,
                            (*step).max(1) as f64,
                        );
                        sc.add_css_class("k-slider");
                        sc.set_value(c.value as f64);
                        let send = self.send.clone();
                        let id = c.id.clone();
                        let vl_c = vl.clone();
                        sc.connect_value_changed(move |s| {
                            let v = s.value().round() as i32;
                            vl_c.set_text(&v.to_string());
                            send(
                                Request::Camera {
                                    action: CameraAction::Set {
                                        control: id.clone(),
                                        value: v,
                                    },
                                },
                                None,
                            );
                        });
                        cam_card.append(&sc);
                    }
                    CameraControlKind::Bool { .. } => {
                        let send = self.send.clone();
                        let id = c.id.clone();
                        let (row, _h) =
                            kit::switch_row(&c.id, &c.label, None, c.value != 0, true, move |on| {
                                send(
                                    Request::Camera {
                                        action: CameraAction::Set {
                                            control: id.clone(),
                                            value: i32::from(on),
                                        },
                                    },
                                    None,
                                );
                            });
                        cam_card.append(&row);
                    }
                    CameraControlKind::Menu { items, .. } => {
                        cam_card.append(&kit::section_kicker(&c.label.to_uppercase()));
                        let seg_items: Vec<(usize, &str)> = items
                            .iter()
                            .enumerate()
                            .map(|(i, (_, n))| (i, n.as_str()))
                            .collect();
                        let active = items.iter().position(|(v, _)| *v == c.value).unwrap_or(0);
                        let send = self.send.clone();
                        let id = c.id.clone();
                        let vals: Vec<i32> = items.iter().map(|(v, _)| *v).collect();
                        cam_card.append(&kit::segmented(&seg_items, active, move |idx| {
                            if let Some(&v) = vals.get(idx) {
                                send(
                                    Request::Camera {
                                        action: CameraAction::Set {
                                            control: id.clone(),
                                            value: v,
                                        },
                                    },
                                    None,
                                );
                            }
                        }));
                    }
                }
            }
            let save_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let pentry = gtk::Entry::new();
            pentry.set_hexpand(true);
            pentry.set_placeholder_text(Some("Save current as preset name"));
            pentry.set_text(&self.cam_preset_name.borrow());
            pentry.add_css_class("studio-entry");
            let w = Rc::downgrade(self);
            pentry.connect_changed(move |e| {
                if let Some(st) = w.upgrade() {
                    *st.cam_preset_name.borrow_mut() = e.text().to_string();
                }
            });
            let save_btn = gtk::Button::with_label("Save preset");
            save_btn.add_css_class("flat-chip");
            let controls_map: BTreeMap<String, i32> = s
                .camera
                .controls
                .iter()
                .map(|c| (c.id.clone(), c.value))
                .collect();
            let w = Rc::downgrade(self);
            save_btn.connect_clicked(move |_| {
                let Some(st) = w.upgrade() else { return };
                let name = st.cam_preset_name.borrow().trim().to_string();
                if name.is_empty() {
                    st.flash("Enter a preset name first", Tone::Error);
                    return;
                }
                (st.send)(
                    Request::SaveCameraPreset {
                        preset: CameraPreset {
                            name,
                            controls: controls_map.clone(),
                        },
                    },
                    None,
                );
            });
            save_row.append(&pentry);
            save_row.append(&save_btn);
            cam_card.append(&save_row);
        }
        cam_col.append(&cam_card);

        cols.append(&mat_col);
        cols.append(&cam_col);
        self.body.append(&cols);
    }

    fn mat_quick_chips(&self) -> kit::WrapBox {
        let wrap = kit::WrapBox::new(6, 6);
        let items: &[(&str, MatAction)] = &[
            ("Auto", MatAction::Auto),
            ("Crimson", MatAction::Color(mm700::DEFAULT_ON_AIR)),
            ("Frost", MatAction::Color(mm700::DEFAULT_IDLE)),
            ("Amber", MatAction::Color(mm700::DEFAULT_ATTENTION)),
            ("Off", MatAction::Off),
        ];
        for (lbl, act) in items {
            let b = gtk::Button::with_label(lbl);
            b.add_css_class("flat-chip");
            let send = self.send.clone();
            let act = *act;
            b.connect_clicked(move |_| {
                send(Request::Mat { action: act }, None);
            });
            wrap.append(&b);
        }
        wrap
    }

    /// 3-zone Cairo MM700 RGB mousepad preview (Left edge, Right edge, Logo).
    fn mat_preview(
        &self,
        zones: ZoneColors,
        brightness: u8,
        zone_brightness: mm700::ZoneBrightness,
        mode: MatMode,
        height: i32,
    ) -> gtk::DrawingArea {
        let da = gtk::DrawingArea::new();
        da.set_content_height(height);
        da.set_hexpand(true);
        let scaled = if mode == MatMode::Off {
            ZoneColors::off()
        } else {
            zones.scaled_zones(brightness, zone_brightness)
        };
        da.set_draw_func(move |w, cr, width, height| {
            let ink = Ink::of(w);
            let wf = width as f64;
            let hf = height as f64;
            let pad = 12.0;
            let rx = pad;
            let ry = pad;
            let rw = (wf - pad * 2.0).max(20.0);
            let rh = (hf - pad * 2.0).max(20.0);
            let rad = 10.0;

            let rounded = |cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64| {
                let r = r.min(w * 0.5).min(h * 0.5);
                cr.new_sub_path();
                cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
                cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
                cr.arc(
                    x + r,
                    y + h - r,
                    r,
                    std::f64::consts::FRAC_PI_2,
                    std::f64::consts::PI,
                );
                cr.arc(
                    x + r,
                    y + r,
                    r,
                    std::f64::consts::PI,
                    3.0 * std::f64::consts::FRAC_PI_2,
                );
                cr.close_path();
            };

            // Desk cloth surface.
            rounded(cr, rx, ry, rw, rh, rad);
            cr.set_source_rgb(ink.well.0, ink.well.1, ink.well.2);
            let _ = cr.fill_preserve();
            cr.set_line_width(1.2);
            cr.set_source_rgb(ink.border.0, ink.border.1, ink.border.2);
            let _ = cr.stroke();

            let rgb_f =
                |c: mm700::Rgb| (c.r as f64 / 255.0, c.g as f64 / 255.0, c.b as f64 / 255.0);
            let (lr, lg, lb) = rgb_f(scaled.left);
            let (rr, rg, rb) = rgb_f(scaled.right);
            let (cr_r, cr_g, cr_b) = rgb_f(scaled.logo);
            let lit = |c: mm700::Rgb| if c.is_off() { 0.2 } else { 0.95 };

            // Zone 0: left edge light strip.
            cr.set_line_width(5.0);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_source_rgba(lr, lg, lb, lit(scaled.left));
            cr.new_sub_path();
            cr.move_to(rx + 4.0, ry + 10.0);
            cr.line_to(rx + 4.0, ry + rh - 10.0);
            cr.arc_negative(
                rx + 10.0,
                ry + rh - 10.0,
                6.0,
                std::f64::consts::PI,
                std::f64::consts::FRAC_PI_2,
            );
            cr.line_to(rx + rw * 0.46, ry + rh - 4.0);
            let _ = cr.stroke();

            // Zone 1: right edge light strip.
            cr.set_source_rgba(rr, rg, rb, lit(scaled.right));
            cr.new_sub_path();
            cr.move_to(rx + rw - 4.0, ry + 10.0);
            cr.line_to(rx + rw - 4.0, ry + rh - 10.0);
            cr.arc(
                rx + rw - 10.0,
                ry + rh - 10.0,
                6.0,
                0.0,
                std::f64::consts::FRAC_PI_2,
            );
            cr.line_to(rx + rw * 0.54, ry + rh - 4.0);
            let _ = cr.stroke();

            // Soft perimeter glow.
            if !scaled.left.is_off() || !scaled.right.is_off() {
                cr.set_line_width(12.0);
                cr.set_source_rgba(lr, lg, lb, 0.16);
                cr.move_to(rx + 4.0, ry + 12.0);
                cr.line_to(rx + 4.0, ry + rh - 12.0);
                let _ = cr.stroke();
                cr.set_source_rgba(rr, rg, rb, 0.16);
                cr.move_to(rx + rw - 4.0, ry + 12.0);
                cr.line_to(rx + rw - 4.0, ry + rh - 12.0);
                let _ = cr.stroke();
            }

            // Zone 2: corner logo mark.
            let lx = rx + rw - 24.0;
            let ly = ry + 20.0;
            cr.arc(lx, ly, 9.0, 0.0, std::f64::consts::TAU);
            cr.set_source_rgba(
                cr_r,
                cr_g,
                cr_b,
                if scaled.logo.is_off() { 0.25 } else { 0.22 },
            );
            let _ = cr.fill();
            cr.arc(lx, ly, 4.5, 0.0, std::f64::consts::TAU);
            cr.set_source_rgba(cr_r, cr_g, cr_b, lit(scaled.logo));
            let _ = cr.fill();

            // Zone labels.
            cr.set_font_size(10.0);
            cr.set_source_rgb(ink.dim.0, ink.dim.1, ink.dim.2);
            cr.move_to(rx + 14.0, ry + 22.0);
            let _ = cr.show_text("L");
            cr.move_to(rx + rw - 66.0, ry + 24.0);
            let _ = cr.show_text("LOGO");
            cr.move_to(rx + rw - 22.0, ry + rh - 14.0);
            let _ = cr.show_text("R");
        });
        da
    }
}
