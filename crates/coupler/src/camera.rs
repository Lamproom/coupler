//! Elgato Cam Link 4K (and generic V4L2 camera) discovery and control thread.
//!
//! Uses `v4l2-ctl` with a short timeout off the daemon lock, skips metadata
//! video nodes with zero controls, and re-reads after every write to confirm
//! what the hardware applied.

use crate::daemon::{Shared, update};
use crate::notify::{self, Inotify};
use coupler_core::camera::{self, CameraAction, CameraControlKind, CameraState};
use coupler_core::config::{CameraConfig, Config};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const SYS_V4L: &str = "/sys/class/video4linux";
const RUN_TIMEOUT: Duration = Duration::from_secs(4);
const TOOL: &str = "v4l2-ctl";

pub enum Cmd {
    Apply(CameraAction, mpsc::Sender<Result<String, String>>),
    Config(Box<Config>),
    Refresh,
}

fn clean_v4l_name(raw: &str) -> String {
    let s = raw.trim();
    let dedup = if let Some((a, b)) = s.split_once(": ")
        && a == b
    {
        a
    } else {
        s
    };
    coupler_core::sources::clean(dedup)
}

fn find_device(cfg: &CameraConfig) -> Option<(PathBuf, String)> {
    if let Some(dev) = cfg.device.as_deref().filter(|s| !s.trim().is_empty()) {
        let path = PathBuf::from(dev.trim());
        if path.exists() {
            let name = path
                .file_name()
                .and_then(|n| std::fs::read_to_string(Path::new(SYS_V4L).join(n).join("name")).ok())
                .map(|s| clean_v4l_name(&s))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Cam Link 4K".into());
            return Some((path, name));
        }
        return None;
    }
    let mut entries: Vec<_> = std::fs::read_dir(SYS_V4L).ok()?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    let mut preferred = Vec::new();
    let mut fallback = Vec::new();
    for e in entries {
        let fname = e.file_name();
        let node_name = fname.to_string_lossy();
        if !node_name.starts_with("video") {
            continue;
        }
        let dev = Path::new("/dev").join(&fname);
        let name =
            clean_v4l_name(&std::fs::read_to_string(e.path().join("name")).unwrap_or_default());
        let uevent = std::fs::read_to_string(e.path().join("device/uevent")).unwrap_or_default();
        let is_cam_link = uevent.to_ascii_lowercase().contains("fd9/66")
            || uevent.to_ascii_lowercase().contains("0fd9:0066")
            || name.to_ascii_lowercase().contains("cam link");
        let label = if name.is_empty() {
            node_name.into_owned()
        } else {
            name
        };
        if is_cam_link {
            preferred.push((dev, label));
        } else {
            fallback.push((dev, label));
        }
    }
    // Prefer a Cam Link node that actually exposes V4L2 controls (skips metadata nodes).
    for (dev, label) in preferred.into_iter().chain(fallback) {
        if let Ok(out) = read_controls(&dev)
            && !camera::parse_controls(&out).is_empty()
        {
            return Some((dev, label));
        }
    }
    None
}

fn read_controls(dev: &Path) -> Result<String, String> {
    let argv = vec![
        TOOL.to_string(),
        "-d".into(),
        dev.display().to_string(),
        "--list-ctrls-menus".into(),
    ];
    crate::calls::output(&argv, RUN_TIMEOUT)
}

fn set_controls(dev: &Path, pairs: &[(&str, i32)]) -> Result<(), String> {
    if pairs.is_empty() {
        return Ok(());
    }
    let spec = pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    let argv = vec![
        TOOL.to_string(),
        "-d".into(),
        dev.display().to_string(),
        "--set-ctrl".into(),
        spec,
    ];
    crate::calls::output(&argv, RUN_TIMEOUT).map(|_| ())
}

fn probe(cfg: &Config) -> CameraState {
    let tool_available = coupler_core::paths::on_path(TOOL);
    let presets = cfg.camera_preset.iter().map(|p| p.info()).collect();
    if !cfg.camera.enabled {
        return CameraState {
            tool_available,
            presets,
            ..Default::default()
        };
    }
    if !tool_available {
        return CameraState {
            tool_available: false,
            presets,
            error: Some("v4l2-ctl is not installed (install v4l-utils)".into()),
            ..Default::default()
        };
    }
    let Some((dev, name)) = find_device(&cfg.camera) else {
        return CameraState {
            tool_available: true,
            presets,
            ..Default::default()
        };
    };
    match read_controls(&dev) {
        Ok(out) => {
            let controls = camera::parse_controls(&out);
            let active_preset = camera::matching_preset(&presets, &controls);
            CameraState {
                present: true,
                device: Some(dev.display().to_string()),
                name,
                controls,
                active_preset,
                presets,
                tool_available: true,
                error: None,
            }
        }
        Err(e) => CameraState {
            present: false,
            device: Some(dev.display().to_string()),
            name,
            controls: vec![],
            active_preset: None,
            presets,
            tool_available: true,
            error: Some(e),
        },
    }
}

fn apply(
    cfg: &Config,
    cur: &CameraState,
    action: &CameraAction,
) -> (Result<String, String>, CameraState) {
    if !cur.tool_available {
        return (
            Err("v4l2-ctl is not installed (install v4l-utils)".into()),
            cur.clone(),
        );
    }
    let Some(dev_str) = cur.device.as_deref() else {
        return (
            Err("no camera with V4L2 controls found".into()),
            cur.clone(),
        );
    };
    let dev = Path::new(dev_str);
    let res = match action {
        CameraAction::Preset(name) => {
            let Some(p) = cfg.camera_preset(name) else {
                return (Err(format!("no camera preset called {name}")), cur.clone());
            };
            let pairs: Vec<(&str, i32)> =
                p.controls.iter().map(|(k, v)| (k.as_str(), *v)).collect();
            set_controls(dev, &pairs).map(|()| format!("camera {name}"))
        }
        CameraAction::Set { control, value } => {
            if !cur.controls.iter().any(|c| &c.id == control) {
                return (
                    Err(format!("camera has no control `{control}`")),
                    cur.clone(),
                );
            }
            set_controls(dev, &[(control.as_str(), *value)])
                .map(|()| format!("camera {control} {value}"))
        }
        CameraAction::Reset => {
            let pairs: Vec<(&str, i32)> = cur
                .controls
                .iter()
                .map(|c| {
                    let def = match &c.kind {
                        CameraControlKind::Int { default, .. } => *default,
                        CameraControlKind::Bool { default } => i32::from(*default),
                        CameraControlKind::Menu { default, .. } => *default,
                    };
                    (c.id.as_str(), def)
                })
                .collect();
            set_controls(dev, &pairs).map(|()| "camera reset to defaults".into())
        }
    };
    let refreshed = probe(cfg);
    (res, refreshed)
}

pub fn run(d: Shared, rx: mpsc::Receiver<Cmd>) {
    let system_enabled =
        std::env::var_os("COUPLER_NO_SYSTEM").is_none_or(|v| v.is_empty() || v == "0");
    let mut cfg = d.lock().yard.config().clone();
    let ino = Inotify::new().ok();
    if let Some(i) = &ino {
        let _ = i.add(Path::new("/dev"), notify::CHANGES);
    }
    let mut state = if system_enabled {
        probe(&cfg)
    } else {
        CameraState {
            tool_available: coupler_core::paths::on_path(TOOL),
            presets: cfg.camera_preset.iter().map(|p| p.info()).collect(),
            ..Default::default()
        }
    };
    update(&d, |y| {
        y.set_camera(state.clone());
    });
    let mut last_probe = Instant::now();

    loop {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Cmd::Apply(action, reply)) => {
                if !system_enabled {
                    let _ = reply.send(Err("camera control disabled in isolated mode".into()));
                    continue;
                }
                let (res, next) = apply(&cfg, &state, &action);
                state = next;
                update(&d, |y| {
                    y.set_camera(state.clone());
                });
                let _ = reply.send(res);
            }
            Ok(Cmd::Config(next_cfg)) => {
                cfg = *next_cfg;
                if system_enabled {
                    state = probe(&cfg);
                    update(&d, |y| {
                        y.set_camera(state.clone());
                    });
                }
            }
            Ok(Cmd::Refresh) => {
                if system_enabled {
                    state = probe(&cfg);
                    update(&d, |y| {
                        y.set_camera(state.clone());
                    });
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if system_enabled
                    && cfg.camera.enabled
                    && let Some(i) = &ino
                    && i.wait(Some(Duration::ZERO))
                        .is_ok_and(|evs| evs.iter().any(|e| e.name.starts_with("video")))
                    && last_probe.elapsed() >= Duration::from_secs(1)
                {
                    last_probe = Instant::now();
                    state = probe(&cfg);
                    update(&d, |y| {
                        y.set_camera(state.clone());
                    });
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}
