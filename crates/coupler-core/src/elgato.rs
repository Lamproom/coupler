//! Elgato Key Lights over their local HTTP API (port 9123,
//! `/elgato/lights`), and what a preset means for each light.
//!
//! The API is unofficial; what is here is what a Key Light on firmware 1.0.3
//! answers. A tiny HTTP/1.1 client over a TCP stream with short timeouts is
//! all it needs, so nothing here pulls in an HTTP stack.

use crate::config::{Config, LightConfig, Preset};
use crate::model::LightState;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub const PATH: &str = "/elgato/lights";

/// How long one request may take: a light that does not answer in this
/// time counts as unreachable until the next ask.
pub const TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Wire {
    number_of_lights: u32,
    lights: Vec<WireLight>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
struct WireLight {
    on: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brightness: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<u16>,
}

/// What to set on one light. `None` leaves that setting as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Set {
    pub on: bool,
    pub brightness: Option<u8>,
    pub mireds: Option<u16>,
}

/// The body of a PUT.
pub fn body(s: &Set) -> String {
    serde_json::to_string(&Wire {
        number_of_lights: 1,
        lights: vec![WireLight {
            on: s.on as u8,
            brightness: s.brightness,
            temperature: s.mireds,
        }],
    })
    .expect("a light always serializes")
}

/// A light's answer to GET (or PUT, which answers with the new state).
pub fn parse_state(json: &str) -> Result<LightState> {
    let w: Wire = serde_json::from_str(json).context("not a key light answer")?;
    let l = w
        .lights
        .first()
        .ok_or_else(|| anyhow!("the light lists no lights"))?;
    Ok(LightState {
        on: l.on != 0,
        brightness: l.brightness.unwrap_or(0),
        mireds: l.temperature.unwrap_or(0),
    })
}

/// What `preset` sets on `light`: on, its role's brightness and the
/// preset's temperature.
pub fn preset_set(light: &LightConfig, preset: &Preset) -> Set {
    Set {
        on: true,
        brightness: preset.level(light.role.as_deref()),
        mireds: preset.mireds,
    }
}

/// The preset every lit light matches, if there is one. Unlit or
/// unreachable lights do not count; no light lit means no preset.
pub fn matching_preset<'a>(
    cfg: &'a Config,
    states: &[(String, Option<LightState>)],
) -> Option<&'a Preset> {
    let lit: Vec<(&LightConfig, &LightState)> = states
        .iter()
        .filter_map(|(name, st)| {
            let st = st.as_ref().filter(|s| s.on)?;
            Some((cfg.light.iter().find(|l| &l.name == name)?, st))
        })
        .collect();
    if lit.is_empty() {
        return None;
    }
    cfg.preset.iter().find(|p| {
        lit.iter().all(|(l, st)| {
            p.level(l.role.as_deref())
                .is_none_or(|b| b == st.brightness)
                && p.mireds.is_none_or(|m| m == st.mireds)
        })
    })
}

/// The lit lights that no longer match `preset` (changed from the Elgato
/// app or the light's buttons), with what they are now.
pub fn drift(
    cfg: &Config,
    preset: &Preset,
    states: &[(String, Option<LightState>)],
) -> Vec<(String, LightState)> {
    states
        .iter()
        .filter_map(|(name, st)| {
            let st = st.filter(|s| s.on)?;
            let l = cfg.light.iter().find(|l| &l.name == name)?;
            let want = preset_set(l, preset);
            let off = want.brightness.is_some_and(|b| b != st.brightness)
                || want.mireds.is_some_and(|m| m != st.mireds);
            off.then(|| (name.clone(), st))
        })
        .collect()
}

/// `preset` with the levels the drifted lights have now: what Save to the
/// preset writes. A light without a role sets `brightness`.
pub fn preset_from(cfg: &Config, name: &str, lights: &[(String, LightState)]) -> Preset {
    let mut p = Preset {
        name: name.to_string(),
        ..Default::default()
    };
    for (light, st) in lights {
        let role = cfg
            .light
            .iter()
            .find(|l| &l.name == light)
            .and_then(|l| l.role.as_deref());
        let slot = match role {
            Some("key") => &mut p.key,
            Some("fill") => &mut p.fill,
            Some("back") => &mut p.back,
            _ => &mut p.brightness,
        };
        *slot = Some(st.brightness.clamp(1, 100));
        p.mireds = Some(st.mireds.clamp(143, 344));
    }
    p
}

/// One HTTP exchange with a light. `body` makes it a PUT.
pub fn request(light: &LightConfig, body: Option<&str>) -> Result<String> {
    let addr = (light.address.as_str(), light.port)
        .to_socket_addrs()
        .with_context(|| format!("cannot resolve {}", light.address))?
        .next()
        .ok_or_else(|| anyhow!("{} has no address", light.address))?;
    let mut s = TcpStream::connect_timeout(&addr, TIMEOUT)
        .with_context(|| format!("{} ({}) does not answer", light.name, light.address))?;
    s.set_read_timeout(Some(TIMEOUT))?;
    s.set_write_timeout(Some(TIMEOUT))?;
    s.write_all(request_bytes(&light.address, body).as_bytes())?;
    // A light may keep the connection open despite `Connection: close`, so
    // stop reading once the body is all there.
    let mut raw = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let n = s
            .read(&mut buf)
            .with_context(|| format!("{} stopped answering", light.name))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if complete(&raw) {
            break;
        }
    }
    parse_response(&raw)
}

/// The response has its headers and as much body as Content-Length says.
pub fn complete(raw: &[u8]) -> bool {
    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
    let len = head.lines().find_map(|l| {
        l.strip_prefix("content-length:")
            .and_then(|v| v.trim().parse::<usize>().ok())
    });
    match len {
        Some(n) => raw.len() >= end + 4 + n,
        // Chunked: the last chunk ends it.
        None if head.contains("chunked") => raw.ends_with(b"0\r\n\r\n"),
        None => false,
    }
}

pub fn request_bytes(host: &str, body: Option<&str>) -> String {
    match body {
        Some(b) => format!(
            "PUT {PATH} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
            b.len()
        ),
        None => format!("GET {PATH} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
    }
}

/// The body of a 2xx response, chunked or not.
pub fn parse_response(raw: &[u8]) -> Result<String> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow!("the light sent half an answer"))?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| anyhow!("the light's answer has no status"))?;
    if !(200..300).contains(&status) {
        return Err(anyhow!("the light answered HTTP {status}"));
    }
    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    if !chunked {
        return Ok(body.to_string());
    }
    let mut out = String::new();
    let mut rest = body;
    while let Some((size, after)) = rest.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        // `get`: a size that is past the end, or lands inside a character, is
        // a broken answer, not a panic.
        let (Some(chunk), Some(next)) = (after.get(..n), after.get(n..)) else {
            break;
        };
        if n == 0 {
            break;
        }
        out.push_str(chunk);
        rest = next.trim_start_matches("\r\n");
    }
    Ok(out)
}

/// Reads a light.
pub fn get(light: &LightConfig) -> Result<LightState> {
    parse_state(&request(light, None)?)
}

/// Sets a light and returns what it says it is now.
pub fn put(light: &LightConfig, s: &Set) -> Result<LightState> {
    let answer = request(light, Some(&body(s)))?;
    // A light answers a PUT with its new state; one that answers with
    // nothing is read back.
    parse_state(&answer).or_else(|_| get(light))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::parse(include_str!("../../../packaging/examples/config.toml")).unwrap()
    }

    #[test]
    fn wire_format() {
        let s = parse_state(
            r#"{"numberOfLights":1,"lights":[{"on":0,"brightness":36,"temperature":312}]}"#,
        )
        .unwrap();
        assert_eq!(
            s,
            LightState {
                on: false,
                brightness: 36,
                mireds: 312
            }
        );
        assert_eq!(
            body(&Set {
                on: true,
                brightness: Some(36),
                mireds: Some(312)
            }),
            r#"{"numberOfLights":1,"lights":[{"on":1,"brightness":36,"temperature":312}]}"#
        );
        assert_eq!(
            body(&Set {
                on: false,
                ..Default::default()
            }),
            r#"{"numberOfLights":1,"lights":[{"on":0}]}"#
        );
        assert!(parse_state("{}").is_err());
    }

    #[test]
    fn responses() {
        let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        assert_eq!(parse_response(ok).unwrap(), "hello");
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), "hello world");
        assert!(parse_response(b"HTTP/1.1 404 Not Found\r\n\r\n").is_err());
        assert!(parse_response(b"garbage").is_err());
        assert!(complete(ok));
        assert!(!complete(&ok[..ok.len() - 1]));
        assert!(complete(chunked));
        assert!(!complete(b"HTTP/1.1 200 OK\r\n"));
        let put = request_bytes("192.168.20.90", Some("{}"));
        assert!(put.starts_with("PUT /elgato/lights HTTP/1.1\r\n"));
        assert!(put.contains("Content-Length: 2\r\n"));
        assert!(put.ends_with("\r\n\r\n{}"));
    }

    #[test]
    fn presets_per_role() {
        let c = cfg();
        let camera = c.preset("camera").unwrap();
        let left = &c.light[0];
        let right = &c.light[1];
        assert_eq!(
            preset_set(left, camera),
            Set {
                on: true,
                brightness: Some(36),
                mireds: Some(312)
            }
        );
        assert_eq!(preset_set(right, camera).brightness, Some(11));
    }

    #[test]
    fn which_preset_is_on() {
        let c = cfg();
        let st = |on, b| {
            Some(LightState {
                on,
                brightness: b,
                mireds: 312,
            })
        };
        let lit = vec![
            ("left".to_string(), st(true, 36)),
            ("right".into(), st(true, 11)),
        ];
        assert_eq!(
            matching_preset(&c, &lit).map(|p| p.name.as_str()),
            Some("camera")
        );
        let tweaked = vec![
            ("left".to_string(), st(true, 52)),
            ("right".into(), st(true, 11)),
        ];
        assert_eq!(matching_preset(&c, &tweaked), None);
        let off = vec![
            ("left".to_string(), st(false, 36)),
            ("right".into(), st(false, 11)),
        ];
        assert_eq!(matching_preset(&c, &off), None);
        // A light that does not answer leaves the others to decide.
        let half = vec![("left".to_string(), st(true, 36)), ("right".into(), None)];
        assert_eq!(
            matching_preset(&c, &half).map(|p| p.name.as_str()),
            Some("camera")
        );
    }

    /// A fake light on a local port answers like a real one.
    #[test]
    fn talks_to_a_light() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut seen = vec![];
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let on = if req.contains("\"on\":1") { 1 } else { 0 };
                let body = format!(
                    r#"{{"numberOfLights":1,"lights":[{{"on":{on},"brightness":36,"temperature":312}}]}}"#
                );
                write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                seen.push(req.lines().next().unwrap_or_default().to_string());
            }
            seen
        });
        let light = LightConfig {
            name: "left".into(),
            address: "127.0.0.1".into(),
            port,
            role: Some("key".into()),
        };
        assert!(!get(&light).unwrap().on);
        let after = put(
            &light,
            &Set {
                on: true,
                brightness: Some(36),
                mireds: Some(312),
            },
        )
        .unwrap();
        assert!(after.on);
        let seen = server.join().unwrap();
        assert_eq!(
            seen,
            vec!["GET /elgato/lights HTTP/1.1", "PUT /elgato/lights HTTP/1.1"]
        );
    }
}
