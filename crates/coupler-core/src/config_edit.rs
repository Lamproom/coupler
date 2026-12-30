//! Writing a preset back into `config.toml` (from the Lights tab: Save to
//! a preset, Save as preset) without losing the file's comments or order.

use crate::config::{CameraPreset, Config, Preset, Scene};
use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, value};

/// `text` with `preset` saved: the settings it carries replace that
/// preset's (the others stay), or a new `[[preset]]` goes at the end of the
/// presets. The result must still be a valid config.
pub fn save_preset(text: &str, preset: &Preset) -> Result<String, String> {
    if preset.name.trim().is_empty() {
        return Err("a preset needs a name".into());
    }
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("config.toml: {e}"))?;
    let presets = doc
        .entry("preset")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or("[preset] in config.toml is not a list of [[preset]] tables")?;
    let found = presets
        .iter()
        .position(|t| t.get("name").and_then(|v| v.as_str()) == Some(preset.name.as_str()));
    let i = match found {
        Some(i) => i,
        None => {
            let mut t = Table::new();
            t.insert("name", value(preset.name.clone()));
            presets.push(t);
            presets.len() - 1
        }
    };
    let table = presets.get_mut(i).expect("found or pushed above");
    let mut set = |key: &str, v: Option<u16>| {
        if let Some(v) = v {
            match table.get_mut(key).and_then(|i| i.as_value_mut()) {
                // Keep the comment after the number.
                Some(old) => {
                    let decor = old.decor().clone();
                    *old = (v as i64).into();
                    *old.decor_mut() = decor;
                }
                None => {
                    table.insert(key, value(v as i64));
                }
            }
        }
    };
    set("key", preset.key.map(u16::from));
    set("fill", preset.fill.map(u16::from));
    set("back", preset.back.map(u16::from));
    set("brightness", preset.brightness.map(u16::from));
    set("mireds", preset.mireds);
    let out = doc.to_string();
    Config::parse(&out)?;
    Ok(out)
}

fn replace_or_clear_str(table: &mut Table, key: &str, v: Option<&str>) {
    match v.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => match table.get_mut(key).and_then(|i| i.as_value_mut()) {
            Some(old) => {
                let decor = old.decor().clone();
                *old = s.into();
                *old.decor_mut() = decor;
            }
            None => {
                table.insert(key, value(s));
            }
        },
        None => {
            table.remove(key);
        }
    }
}

fn replace_or_clear_bool(table: &mut Table, key: &str, v: Option<bool>) {
    match v {
        Some(b) => match table.get_mut(key).and_then(|i| i.as_value_mut()) {
            Some(old) => {
                let decor = old.decor().clone();
                *old = b.into();
                *old.decor_mut() = decor;
            }
            None => {
                table.insert(key, value(b));
            }
        },
        None => {
            table.remove(key);
        }
    }
}

fn replace_or_clear_int(table: &mut Table, key: &str, v: Option<i64>) {
    match v {
        Some(n) => match table.get_mut(key).and_then(|i| i.as_value_mut()) {
            Some(old) => {
                let decor = old.decor().clone();
                *old = n.into();
                *old.decor_mut() = decor;
            }
            None => {
                table.insert(key, value(n));
            }
        },
        None => {
            table.remove(key);
        }
    }
}

/// `text` with `scene` saved (added or updated in place), keeping comments.
/// Validates against `base_cfg` when editing a sibling `rig.toml`.
pub fn save_scene(text: &str, scene: &Scene, base_cfg: Option<&Config>) -> Result<String, String> {
    if scene.name.trim().is_empty() {
        return Err("a scene needs a name".into());
    }
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("TOML error: {e}"))?;
    let scenes = doc
        .entry("scene")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or("[scene] is not a list of [[scene]] tables")?;
    let found = scenes
        .iter()
        .position(|t| t.get("name").and_then(|v| v.as_str()) == Some(scene.name.as_str()));
    let i = match found {
        Some(i) => i,
        None => {
            let mut t = Table::new();
            t.insert("name", value(scene.name.clone()));
            scenes.push(t);
            scenes.len() - 1
        }
    };
    let table = scenes.get_mut(i).expect("found or pushed above");
    replace_or_clear_str(table, "description", scene.description.as_deref());
    replace_or_clear_str(table, "lights", scene.lights.as_deref());
    replace_or_clear_str(table, "mat", scene.mat.as_deref());
    replace_or_clear_int(
        table,
        "headset_sidetone",
        scene.headset_sidetone.map(i64::from),
    );
    replace_or_clear_int(table, "headset_eq", scene.headset_eq.map(i64::from));
    replace_or_clear_str(table, "camera", scene.camera.as_deref());
    replace_or_clear_str(table, "output", scene.output.as_deref());
    replace_or_clear_str(table, "input", scene.input.as_deref());
    replace_or_clear_bool(table, "yeti_mute", scene.yeti_mute);
    replace_or_clear_bool(table, "scarlett_phantom", scene.scarlett_phantom);
    replace_or_clear_bool(
        table,
        "scarlett_direct_monitor",
        scene.scarlett_direct_monitor,
    );
    replace_or_clear_str(table, "scarlett_air", scene.scarlett_air.as_deref());
    replace_or_clear_bool(table, "agents_mute", scene.agents_mute);
    let out = doc.to_string();
    match base_cfg {
        Some(base) => {
            let mut merged = base.clone();
            merged.merge_rig_str(&out)?;
        }
        None => {
            Config::parse(&out)?;
        }
    }
    Ok(out)
}

/// Removes `[[scene]]` named `name` from `text`, preserving comments.
pub fn delete_scene(text: &str, name: &str) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("TOML error: {e}"))?;
    let Some(scenes) = doc
        .get_mut("scene")
        .and_then(|i| i.as_array_of_tables_mut())
    else {
        return Err(format!("no scene called {name}"));
    };
    let Some(i) = scenes
        .iter()
        .position(|t| t.get("name").and_then(|v| v.as_str()) == Some(name))
    else {
        return Err(format!("no scene called {name}"));
    };
    scenes.remove(i);
    if scenes.is_empty() {
        doc.remove("scene");
    }
    Ok(doc.to_string())
}

/// Saves a `[[camera_preset]]` entry into `text`, preserving comments.
pub fn save_camera_preset(
    text: &str,
    preset: &CameraPreset,
    base_cfg: Option<&Config>,
) -> Result<String, String> {
    if preset.name.trim().is_empty() {
        return Err("a camera preset needs a name".into());
    }
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("TOML error: {e}"))?;
    let presets = doc
        .entry("camera_preset")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or("[camera_preset] is not a list of [[camera_preset]] tables")?;
    let found = presets
        .iter()
        .position(|t| t.get("name").and_then(|v| v.as_str()) == Some(preset.name.as_str()));
    let i = match found {
        Some(i) => i,
        None => {
            let mut t = Table::new();
            t.insert("name", value(preset.name.clone()));
            presets.push(t);
            presets.len() - 1
        }
    };
    let table = presets.get_mut(i).expect("found or pushed above");
    let mut inline = InlineTable::new();
    for (k, v) in &preset.controls {
        inline.insert(k, (*v as i64).into());
    }
    table.insert("controls", value(inline));
    let out = doc.to_string();
    match base_cfg {
        Some(base) => {
            let mut merged = base.clone();
            merged.merge_rig_str(&out)?;
        }
        None => {
            Config::parse(&out)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "# my lights\n[lights]\ndefault = \"camera\"\n\n[[preset]]\nname = \"camera\"\nkey = 36\nfill = 11\nmireds = 312     # 344 turned skin orange\n\n[history]\nkeep_days = 400\n";

    #[test]
    fn updates_in_place_keeping_comments() {
        let out = save_preset(
            TEXT,
            &Preset {
                name: "camera".into(),
                key: Some(40),
                mireds: Some(300),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(out.starts_with("# my lights\n"));
        assert!(
            out.contains("key = 40\nfill = 11\nmireds = 300     # 344 turned skin orange\n"),
            "{out}"
        );
        let c = Config::parse(&out).unwrap();
        assert_eq!(c.preset("camera").unwrap().key, Some(40));
        assert_eq!(c.history.keep_days, 400);
    }

    #[test]
    fn adds_a_new_preset() {
        let out = save_preset(
            TEXT,
            &Preset {
                name: "late".into(),
                key: Some(20),
                fill: Some(6),
                mireds: Some(330),
                ..Default::default()
            },
        )
        .unwrap();
        let c = Config::parse(&out).unwrap();
        assert_eq!(c.preset.len(), 2);
        assert_eq!(c.preset("late").unwrap().fill, Some(6));
        // Into an empty file too.
        let out = save_preset(
            "",
            &Preset {
                name: "a".into(),
                key: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(Config::parse(&out).unwrap().preset.len(), 1);
    }

    #[test]
    fn refuses_what_would_not_load() {
        let bad = Preset {
            name: "camera".into(),
            mireds: Some(500),
            ..Default::default()
        };
        assert!(save_preset(TEXT, &bad).is_err());
        assert!(save_preset("[[preset]", &bad).is_err());
    }

    #[test]
    fn edits_scenes_and_camera_presets() {
        let out = save_scene(
            TEXT,
            &Scene {
                name: "call".into(),
                lights: Some("camera".into()),
                mat: Some("crimson".into()),
                scarlett_phantom: Some(true),
                agents_mute: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(out.starts_with("# my lights\n"));
        let c = Config::parse(&out).unwrap();
        assert_eq!(c.scene("call").unwrap().mat.as_deref(), Some("crimson"));
        assert_eq!(c.scene("call").unwrap().agents_mute, Some(true));
        let deleted = delete_scene(&out, "call").unwrap();
        assert!(Config::parse(&deleted).unwrap().scene.is_empty());

        let with_cam = save_camera_preset(
            TEXT,
            &CameraPreset {
                name: "call".into(),
                controls: std::collections::BTreeMap::from([
                    ("brightness".into(), -2),
                    ("contrast".into(), 132),
                ]),
            },
            None,
        )
        .unwrap();
        let c = Config::parse(&with_cam).unwrap();
        assert_eq!(
            c.camera_preset("call").unwrap().controls.get("contrast"),
            Some(&132)
        );
    }
}
