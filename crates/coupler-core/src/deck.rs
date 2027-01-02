//! Steam Deck (or any Switchyard peer reporting a host battery) parsed from
//! `yard peers --json`.
//!
//! Switchyard retains a peer's last `summary.health.battery` while it is down,
//! so a peer whose `state` is not `"up"` is always reported disconnected with no
//! battery (Coupler's rule: a disconnected device has no battery).

use serde::Deserialize;

/// Latest reading for a configured Switchyard peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeckReading {
    pub connected: bool,
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct PeerEntry {
    name: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    health: Option<PeerHealth>,
    #[serde(default)]
    summary: Option<PeerSummary>,
}

#[derive(Debug, Deserialize)]
struct PeerSummary {
    #[serde(default)]
    health: Option<PeerHealth>,
}

#[derive(Debug, Deserialize)]
struct PeerHealth {
    #[serde(default)]
    battery: Option<PeerBattery>,
}

#[derive(Debug, Deserialize)]
struct PeerBattery {
    percent: u32,
    charging: bool,
}

/// Stable device id for a Switchyard peer.
pub fn device_id(peer: &str) -> String {
    format!("yard:{}", peer.trim().to_ascii_lowercase())
}

/// Extracts the reading for `peer_name` from `yard peers --json` output.
/// Returns `Ok(None)` when no peer with that name is present.
pub fn parse_peer(json: &str, peer_name: &str) -> Result<Option<DeckReading>, String> {
    let entries: Vec<PeerEntry> =
        serde_json::from_str(json).map_err(|e| format!("yard peers JSON: {e}"))?;
    let want = peer_name.trim();
    let entry = entries.into_iter().find(|p| p.name == want).or_else(|| {
        // Re-parse only when case-insensitive fallback is needed.
        serde_json::from_str::<Vec<PeerEntry>>(json)
            .ok()?
            .into_iter()
            .find(|p| p.name.eq_ignore_ascii_case(want))
    });
    let Some(entry) = entry else {
        return Ok(None);
    };
    if entry.state != "up" {
        return Ok(Some(DeckReading {
            connected: false,
            battery_percent: None,
            charging: None,
        }));
    }
    let bat = entry
        .summary
        .and_then(|s| s.health)
        .and_then(|h| h.battery)
        .or_else(|| entry.health.and_then(|h| h.battery));
    Ok(Some(DeckReading {
        connected: true,
        battery_percent: bat.as_ref().map(|b| b.percent.min(100) as u8),
        charging: bat.map(|b| b.charging),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_up_and_down_payloads() {
        let up = r#"[
          {
            "name": "rime",
            "state": "up",
            "health": {"host": {"name": "rime"}},
            "summary": {"health": {"host": {"name": "rime"}}}
          },
          {
            "name": "deck",
            "state": "up",
            "health": null,
            "summary": {"health": {"battery": {"percent": 11, "charging": true}}}
          }
        ]"#;
        assert_eq!(
            parse_peer(up, "deck").unwrap(),
            Some(DeckReading {
                connected: true,
                battery_percent: Some(11),
                charging: Some(true),
            })
        );
        assert_eq!(device_id(" Deck "), "yard:deck");

        // Down peer retains stale summary.health.battery in Switchyard; never show it.
        let down = r#"[
          {
            "name": "deck",
            "state": "down",
            "health": null,
            "summary": {"health": {"battery": {"percent": 99, "charging": true}}}
          }
        ]"#;
        assert_eq!(
            parse_peer(down, "deck").unwrap(),
            Some(DeckReading {
                connected: false,
                battery_percent: None,
                charging: None,
            })
        );
    }

    #[test]
    fn handles_extra_fields_fallback_clamp_missing_and_bad_json() {
        let mixed = r#"[
          {
            "name": "Deck",
            "state": "up",
            "summary": {
              "health": {
                "lamp": {"level": "calm"},
                "battery": {"percent": 125, "charging": false}
              }
            }
          }
        ]"#;
        assert_eq!(
            parse_peer(mixed, "deck").unwrap(),
            Some(DeckReading {
                connected: true,
                battery_percent: Some(100),
                charging: Some(false),
            })
        );

        let top_level = r#"[
          {
            "name": "deck",
            "state": "up",
            "health": {"battery": {"percent": 54, "charging": false}},
            "summary": null
          }
        ]"#;
        assert_eq!(
            parse_peer(top_level, "deck").unwrap(),
            Some(DeckReading {
                connected: true,
                battery_percent: Some(54),
                charging: Some(false),
            })
        );

        let no_summary = r#"[{"name": "deck", "state": "up", "summary": null}]"#;
        assert_eq!(
            parse_peer(no_summary, "deck").unwrap(),
            Some(DeckReading {
                connected: true,
                battery_percent: None,
                charging: None,
            })
        );

        assert_eq!(parse_peer(no_summary, "other").unwrap(), None);
        assert!(parse_peer("not json", "deck").is_err());
    }
}
