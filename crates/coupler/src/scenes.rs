//! Declarative desk scene runner: coordinates Coupler hardware (key lights,
//! MM700 doorway mat, Arctis headset sidetone/EQ, Cam Link 4K V4L2 preset) and
//! Points (default output/input, Scarlett 48V/Direct Monitor/Air, Yeti X mute,
//! workspace-10 `agents_mute`). Runs off the daemon lock and records per-step
//! outcomes on the yard.

use crate::daemon::{Shared, update};
use coupler_core::config::Scene;
use coupler_core::mm700::{self, MatAction};
use coupler_core::model::SceneStepResult;
use coupler_core::protocol::{HeadsetAction, LightAction};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

fn points_socket() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("points/points.sock")
}

fn send_points(req: &serde_json::Value) -> Result<String, String> {
    let sock = points_socket();
    let mut s =
        UnixStream::connect(&sock).map_err(|_| "Points daemon is not running".to_string())?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(6)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
    let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    line.push('\n');
    s.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(s)
        .read_line(&mut reply)
        .map_err(|e| format!("Points did not answer: {e}"))?;
    let v: serde_json::Value =
        serde_json::from_str(&reply).map_err(|e| format!("bad reply from Points: {e}"))?;
    if v.get("ok").and_then(|b| b.as_bool()) == Some(true) {
        Ok(v.get("said")
            .and_then(|s| s.as_str())
            .unwrap_or("ok")
            .to_string())
    } else {
        Err(v
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("Points refused the command")
            .to_string())
    }
}

fn record(results: &mut Vec<SceneStepResult>, step: &str, res: Result<String, String>) {
    match res {
        Ok(detail) => results.push(SceneStepResult {
            step: step.into(),
            ok: true,
            detail,
        }),
        Err(detail) => results.push(SceneStepResult {
            step: step.into(),
            ok: false,
            detail,
        }),
    }
}

/// Applies a named scene from the current config, returning `(summary, results)`.
pub fn run_scene(d: &Shared, name: &str) -> Result<(String, Vec<SceneStepResult>), String> {
    let scene: Scene = {
        let st = d.lock();
        let cfg = st.yard.config();
        match cfg.scene(name) {
            Some(s) => s.clone(),
            None => {
                let names: Vec<&str> = cfg.scene.iter().map(|s| s.name.as_str()).collect();
                if names.is_empty() {
                    return Err(format!("no scene called {name}: none are configured"));
                }
                return Err(format!(
                    "no scene called {name} (there is {})",
                    names.join(", ")
                ));
            }
        }
    };

    let mut results = Vec::new();

    if let Some(lights) = &scene.lights {
        let action = if lights == "off" {
            LightAction::Off
        } else {
            LightAction::Preset(lights.clone())
        };
        let (tx, rx) = mpsc::channel();
        d.lights_apply(action, tx);
        let res = rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| Err("the lights did not answer in time".into()));
        record(&mut results, "lights", res);
    }

    if let Some(mat_spec) = &scene.mat {
        let action = if mat_spec.eq_ignore_ascii_case("auto") {
            Ok(MatAction::Auto)
        } else {
            mm700::parse_color(mat_spec).map(|c| {
                if c.is_off() {
                    MatAction::Off
                } else {
                    MatAction::Color(c)
                }
            })
        };
        let res = action.and_then(|a| d.mat_apply(a, Duration::from_secs(5)));
        record(&mut results, "mat", res);
    }

    if let Some(cam_preset) = &scene.camera {
        let res = d.camera_apply(
            coupler_core::camera::CameraAction::Preset(cam_preset.clone()),
            Duration::from_secs(6),
        );
        record(&mut results, "camera", res);
    }

    if let Some(sidetone) = scene.headset_sidetone {
        let res = crate::daemon::set_headset(d, HeadsetAction::Sidetone(sidetone));
        record(&mut results, "headset.sidetone", res);
    }

    if let Some(eq) = scene.headset_eq {
        let res = crate::daemon::set_headset(d, HeadsetAction::Eq(eq));
        record(&mut results, "headset.eq", res);
    }

    if let Some(out) = &scene.output {
        let res = send_points(&serde_json::json!({
            "cmd": "pick",
            "input": false,
            "name": out,
        }));
        record(&mut results, "points.output", res);
    }

    if let Some(inp) = &scene.input {
        let res = send_points(&serde_json::json!({
            "cmd": "pick",
            "input": true,
            "name": inp,
        }));
        record(&mut results, "points.input", res);
    }

    if let Some(mute) = scene.yeti_mute {
        let res = send_points(&serde_json::json!({
            "cmd": "hardware",
            "action": { "kind": "yeti_mute", "on": mute },
        }));
        record(&mut results, "points.yeti_mute", res);
    }

    if let Some(on) = scene.scarlett_phantom {
        let res = send_points(&serde_json::json!({
            "cmd": "hardware",
            "action": { "kind": "scarlett_phantom", "on": on },
        }));
        record(&mut results, "points.scarlett_48v", res);
    }

    if let Some(on) = scene.scarlett_direct_monitor {
        let res = send_points(&serde_json::json!({
            "cmd": "hardware",
            "action": { "kind": "scarlett_direct_monitor", "on": on },
        }));
        record(&mut results, "points.scarlett_monitor", res);
    }

    if let Some(air) = &scene.scarlett_air {
        let res = send_points(&serde_json::json!({
            "cmd": "hardware",
            "action": { "kind": "scarlett_air", "mode": air },
        }));
        record(&mut results, "points.scarlett_air", res);
    }

    if let Some(mute_agents) = scene.agents_mute {
        let res = send_points(&serde_json::json!({
            "cmd": "mute_workspace",
            "workspace": "10",
            "on": mute_agents,
        }));
        record(&mut results, "points.agents_mute", res);
    }

    update(d, |y| {
        y.set_active_scene(Some(scene.name.clone()), results.clone());
    });

    let failed: Vec<&str> = results
        .iter()
        .filter(|r| !r.ok)
        .map(|r| r.step.as_str())
        .collect();
    let summary = if failed.is_empty() {
        format!("scene {} ({} steps)", scene.name, results.len())
    } else {
        format!(
            "scene {} ({}/{} ok; failed: {})",
            scene.name,
            results.len() - failed.len(),
            results.len(),
            failed.join(", ")
        )
    };
    Ok((summary, results))
}
