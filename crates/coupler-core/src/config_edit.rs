//! Writing a preset back into `config.toml` (from the Lights tab: Save to
//! a preset, Save as preset) without losing the file's comments or order.

use crate::config::{Config, Preset};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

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
}
