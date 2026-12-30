//! Elgato Cam Link 4K (and generic V4L2 camera) control parsing and presets.
//!
//! Reads the output of `v4l2-ctl -d /dev/videoN --list-ctrls-menus`, keeping
//! integer, boolean, and menu controls. Metadata-only V4L2 nodes produce an
//! empty list and are skipped by the daemon.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Elgato USB vendor and Cam Link 4K product ids.
pub const CAM_LINK_VENDOR: u16 = 0x0fd9;
pub const CAM_LINK_PRODUCT: u16 = 0x0066;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraControlKind {
    Int {
        min: i32,
        max: i32,
        step: i32,
        default: i32,
    },
    Bool {
        default: bool,
    },
    Menu {
        min: i32,
        max: i32,
        default: i32,
        items: Vec<(i32, String)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraControl {
    pub id: String,
    pub label: String,
    pub kind: CameraControlKind,
    pub value: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CameraPresetInfo {
    pub name: String,
    pub summary: String,
    #[serde(default)]
    pub controls: BTreeMap<String, i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraState {
    pub present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<CameraControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<CameraPresetInfo>,
    #[serde(default)]
    pub tool_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for CameraState {
    fn default() -> Self {
        Self {
            present: false,
            device: None,
            name: "Cam Link 4K".into(),
            controls: vec![],
            active_preset: None,
            presets: vec![],
            tool_available: false,
            error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraAction {
    Preset(String),
    Set { control: String, value: i32 },
    Reset,
}

pub fn label_for(id: &str) -> String {
    match id {
        "brightness" => "Brightness".into(),
        "contrast" => "Contrast".into(),
        "saturation" => "Saturation".into(),
        "hue" => "Hue".into(),
        "white_balance_temperature" => "White balance".into(),
        "white_balance_automatic" => "Auto white balance".into(),
        "exposure_time_absolute" => "Exposure time".into(),
        "auto_exposure" => "Auto exposure".into(),
        "sharpness" => "Sharpness".into(),
        "gain" => "Gain".into(),
        other => {
            let s = other.replace('_', " ");
            let mut chars = s.chars();
            match chars.next() {
                Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

pub fn summarize_controls(controls: &BTreeMap<String, i32>) -> String {
    controls
        .iter()
        .map(|(k, v)| format!("{k} {v}"))
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

fn parse_kv(rest: &str) -> BTreeMap<&str, &str> {
    let mut map = BTreeMap::new();
    for tok in rest.split_whitespace() {
        if let Some((k, v)) = tok.split_once('=') {
            map.insert(k, v);
        }
    }
    map
}

/// Parses `v4l2-ctl -d /dev/videoN --list-ctrls-menus` output.
pub fn parse_controls(output: &str) -> Vec<CameraControl> {
    let mut out: Vec<CameraControl> = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Menu option line: e.g. "\t\t\t\t1: Manual Mode" (only when the previous
        // control is a menu and the token before ':' is a plain integer).
        if let Some(last) = out.last_mut()
            && let CameraControlKind::Menu { items, .. } = &mut last.kind
            && let Some((num, name)) = trimmed.split_once(':')
            && let Ok(idx) = num.trim().parse::<i32>()
        {
            items.push((idx, crate::sources::clean(name.trim())));
            continue;
        }
        // Control line: "<id> 0x00980900 (int) : min=-128 max=127 step=1 default=0 value=0"
        let Some((left, right)) = trimmed.split_once(':') else {
            continue;
        };
        let mut head = left.split_whitespace();
        let Some(id) = head.next() else { continue };
        let Some(hex_id) = head.next() else { continue };
        if !hex_id.starts_with("0x") {
            continue;
        }
        let Some(raw_kind) = head.next() else {
            continue;
        };
        let kind_name = raw_kind.trim_matches(|c| c == '(' || c == ')');
        let kv = parse_kv(right);
        let value = match kv.get("value").and_then(|s| s.parse::<i32>().ok()) {
            Some(v) => v,
            None => continue,
        };
        let default = kv
            .get("default")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(value);
        let kind = match kind_name {
            "int" => {
                let min = kv
                    .get("min")
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(0);
                let max = kv
                    .get("max")
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(255);
                let step = kv
                    .get("step")
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(1)
                    .max(1);
                CameraControlKind::Int {
                    min,
                    max,
                    step,
                    default,
                }
            }
            "bool" => CameraControlKind::Bool {
                default: default != 0,
            },
            "menu" => {
                let min = kv
                    .get("min")
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(0);
                let max = kv
                    .get("max")
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(0);
                CameraControlKind::Menu {
                    min,
                    max,
                    default,
                    items: vec![],
                }
            }
            _ => continue,
        };
        out.push(CameraControl {
            id: id.to_string(),
            label: label_for(id),
            kind,
            value,
        });
    }
    out
}

/// Returns the first preset whose declared controls all match the camera's current values.
pub fn matching_preset(presets: &[CameraPresetInfo], controls: &[CameraControl]) -> Option<String> {
    if controls.is_empty() {
        return None;
    }
    presets.iter().find_map(|p| {
        if p.controls.is_empty() {
            return None;
        }
        let all_match = p.controls.iter().all(|(k, want)| {
            controls
                .iter()
                .find(|c| &c.id == k)
                .is_some_and(|c| c.value == *want)
        });
        all_match.then(|| p.name.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real `v4l2-ctl -d /dev/video0 --list-ctrls-menus` shape on Cam Link 4K,
    /// including the 21-space right-aligned indentation and `flags=has-min-max`.
    #[test]
    fn parses_cam_link_4k_controls() {
        let out = r#"
User Controls

                     brightness 0x00980900 (int)    : min=-128 max=127 step=1 default=0 value=-4 flags=has-min-max
                       contrast 0x00980901 (int)    : min=0 max=255 step=1 default=128 value=132 flags=has-min-max
                     saturation 0x00980902 (int)    : min=0 max=255 step=1 default=128 value=120 flags=has-min-max
                            hue 0x00980903 (int)    : min=-128 max=127 step=1 default=0 value=0 flags=has-min-max
"#;
        let ctrls = parse_controls(out);
        assert_eq!(ctrls.len(), 4);
        assert_eq!(ctrls[0].id, "brightness");
        assert_eq!(ctrls[0].value, -4);
        assert_eq!(
            ctrls[0].kind,
            CameraControlKind::Int {
                min: -128,
                max: 127,
                step: 1,
                default: 0
            }
        );
        assert_eq!(ctrls[1].value, 132);
        let presets = vec![
            CameraPresetInfo {
                name: "neutral".into(),
                summary: "brightness 0".into(),
                controls: BTreeMap::from([("brightness".into(), 0), ("contrast".into(), 128)]),
            },
            CameraPresetInfo {
                name: "call".into(),
                summary: "brightness -4".into(),
                controls: BTreeMap::from([("brightness".into(), -4), ("contrast".into(), 132)]),
            },
        ];
        assert_eq!(matching_preset(&presets, &ctrls), Some("call".into()));
    }

    #[test]
    fn parses_webcam_bool_and_menu_controls() {
        let out = r#"
        white_balance_automatic 0x0098090c (bool)   : default=1 value=0
                  auto_exposure 0x009a0901 (menu)   : min=0 max=3 default=3 value=1
				1: Manual Mode
				3: Aperture Priority Mode
         exposure_time_absolute 0x009a0902 (int)    : min=3 max=2047 step=1 default=250 value=166
"#;
        let ctrls = parse_controls(out);
        assert_eq!(ctrls.len(), 3);
        assert_eq!(ctrls[0].kind, CameraControlKind::Bool { default: true });
        assert_eq!(ctrls[0].value, 0);
        assert_eq!(
            ctrls[1].kind,
            CameraControlKind::Menu {
                min: 0,
                max: 3,
                default: 3,
                items: vec![
                    (1, "Manual Mode".into()),
                    (3, "Aperture Priority Mode".into())
                ],
            }
        );
        assert_eq!(ctrls[2].value, 166);
        assert!(parse_controls("").is_empty());
    }
}
