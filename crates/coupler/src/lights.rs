//! The key lights: one thread asks each light once a minute (to catch the
//! Elgato app) and right after any change Coupler makes, and carries out
//! `coupler light`. Lights are asked in parallel, each with a short
//! timeout, so one that is unplugged never holds up the other.

use crate::daemon::{Shared, update};
use coupler_core::config::{Config, LightConfig};
use coupler_core::elgato::{self, Set};
use coupler_core::model::LightState;
use coupler_core::protocol::LightAction;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub enum Cmd {
    Apply(LightAction, mpsc::Sender<Result<String, String>>),
    Config(Box<Config>),
}

/// Runs `f` on every light at once and collects the answers in order: `None`
/// for a light whose answer made it panic, so one odd light never ends the
/// lights thread.
fn each<T: Send>(lights: &[LightConfig], f: impl Fn(&LightConfig) -> T + Sync) -> Vec<Option<T>> {
    std::thread::scope(|s| {
        let handles: Vec<_> = lights.iter().map(|l| s.spawn(|| f(l))).collect();
        handles.into_iter().map(|h| h.join().ok()).collect()
    })
}

fn poll(d: &Shared, cfg: &Config) {
    let states: Vec<Option<LightState>> = each(&cfg.light, |l| elgato::get(l).ok())
        .into_iter()
        .map(Option::flatten)
        .collect();
    update(d, |y| {
        for (l, s) in cfg.light.iter().zip(states) {
            y.light(&l.name, s);
        }
    });
}

/// What each light should be set to for `action`, given what they are now.
pub fn plan(
    cfg: &Config,
    action: &LightAction,
    now: &[(String, Option<LightState>)],
) -> Result<(Vec<Set>, String), String> {
    let any_on = now.iter().any(|(_, s)| s.is_some_and(|s| s.on));
    let off = || {
        (
            cfg.light
                .iter()
                .map(|_| Set {
                    on: false,
                    ..Default::default()
                })
                .collect(),
            "off".to_string(),
        )
    };
    let preset = |name: Option<&str>| -> Result<(Vec<Set>, String), String> {
        let p = match name {
            Some(n) => cfg.preset(n).ok_or_else(|| {
                let names: Vec<&str> = cfg.preset.iter().map(|p| p.name.as_str()).collect();
                if names.is_empty() {
                    format!("no preset called {n}: the config has none")
                } else {
                    format!("no preset called {n} (there is {})", names.join(", "))
                }
            })?,
            None => match cfg.default_preset() {
                Some(p) => p,
                // No presets: just on, as they were.
                None => {
                    return Ok((
                        cfg.light
                            .iter()
                            .map(|_| Set {
                                on: true,
                                ..Default::default()
                            })
                            .collect(),
                        "on".into(),
                    ));
                }
            },
        };
        Ok((
            cfg.light.iter().map(|l| elgato::preset_set(l, p)).collect(),
            p.name.clone(),
        ))
    };
    if cfg.light.is_empty() {
        return Err(
            "no lights in the config: add a [[light]] to ~/.config/coupler/config.toml".into(),
        );
    }
    match action {
        LightAction::Off => Ok(off()),
        LightAction::On => preset(None),
        LightAction::Toggle if any_on => Ok(off()),
        LightAction::Toggle => preset(None),
        LightAction::Preset(n) => preset(Some(n)),
        LightAction::Custom(p) => Ok((
            cfg.light.iter().map(|l| elgato::preset_set(l, p)).collect(),
            "tuned".into(),
        )),
    }
}

fn apply(d: &Shared, cfg: &Config, action: &LightAction) -> Result<String, String> {
    // A toggle turns on what the lights are now, not what they were at the
    // last poll: the Elgato app may have switched them since.
    if matches!(action, LightAction::Toggle) {
        poll(d, cfg);
    }
    let now = d.lock().yard.light_states();
    let (sets, what) = plan(cfg, action, &now)?;
    let pairs: Vec<(LightConfig, Set)> = cfg.light.iter().cloned().zip(sets).collect();
    let lights: Vec<LightConfig> = pairs.iter().map(|(l, _)| l.clone()).collect();
    let results = each(&lights, |l| {
        let set = pairs
            .iter()
            .find(|(c, _)| c.name == l.name)
            .map(|(_, s)| *s)
            .unwrap_or_default();
        elgato::put(l, &set)
    });
    let mut failed = vec![];
    // The preset they are on now, to catch later changes made elsewhere.
    let applied = cfg
        .preset(&what)
        .filter(|_| pairs.iter().any(|(_, s)| s.on))
        .map(|p| p.name.clone());
    let custom = matches!(action, LightAction::Custom(_));
    update(d, |y| {
        // Tuning by hand is not drift from a preset.
        if applied.is_some() || custom {
            y.set_applied(applied);
        }
        for (l, r) in lights.iter().zip(&results) {
            match r {
                Some(Ok(s)) => y.light(&l.name, Some(*s)),
                Some(Err(e)) => {
                    y.light(&l.name, None);
                    failed.push(format!("{e:#}"));
                }
                None => {
                    y.light(&l.name, None);
                    failed.push(format!("{} gave an answer Coupler cannot read", l.name));
                }
            }
        }
    });
    if failed.len() == lights.len() {
        return Err(failed.join("; "));
    }
    if !failed.is_empty() {
        return Ok(format!("{what}, but {}", failed.join("; ")));
    }
    Ok(what)
}

pub fn run(d: Shared, rx: mpsc::Receiver<Cmd>) {
    let mut cfg = d.lock().yard.config().clone();
    let mut next = Instant::now();
    loop {
        let every = Duration::from_secs(cfg.lights.poll_seconds.max(5) as u64);
        if !cfg.light.is_empty() && Instant::now() >= next {
            poll(&d, &cfg);
            next = Instant::now() + every;
        }
        let wait = if cfg.light.is_empty() {
            Duration::from_secs(3600)
        } else {
            next.saturating_duration_since(Instant::now())
        };
        match rx.recv_timeout(wait) {
            Ok(Cmd::Apply(action, reply)) => {
                let _ = reply.send(apply(&d, &cfg, &action));
                next = Instant::now() + every;
            }
            Ok(Cmd::Config(c)) => {
                cfg = *c;
                next = Instant::now();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::parse(include_str!("../../../packaging/examples/config.toml")).unwrap()
    }

    fn st(on: bool) -> Option<LightState> {
        Some(LightState {
            on,
            brightness: 36,
            mireds: 312,
        })
    }

    #[test]
    fn toggle_follows_the_lights() {
        let c = cfg();
        let off = vec![("left".to_string(), st(false)), ("right".to_string(), None)];
        let (sets, what) = plan(&c, &LightAction::Toggle, &off).unwrap();
        assert_eq!(what, "camera");
        assert_eq!(sets[0].brightness, Some(36));
        assert_eq!(sets[1].brightness, Some(11));
        assert!(sets.iter().all(|s| s.on && s.mireds == Some(312)));
        let one_on = vec![
            ("left".to_string(), st(true)),
            ("right".to_string(), st(false)),
        ];
        let (sets, what) = plan(&c, &LightAction::Toggle, &one_on).unwrap();
        assert_eq!(what, "off");
        assert!(sets.iter().all(|s| !s.on && s.brightness.is_none()));
    }

    #[test]
    fn custom_levels_by_role() {
        let c = cfg();
        let p = coupler_core::config::Preset {
            key: Some(40),
            fill: Some(12),
            mireds: Some(300),
            ..Default::default()
        };
        let (sets, what) = plan(&c, &LightAction::Custom(p), &[]).unwrap();
        assert_eq!(what, "tuned");
        assert_eq!(
            (sets[0].brightness, sets[1].brightness),
            (Some(40), Some(12))
        );
        assert!(sets.iter().all(|s| s.on && s.mireds == Some(300)));
    }

    #[test]
    fn presets_by_name() {
        let c = cfg();
        let (sets, _) = plan(&c, &LightAction::Preset("evening".into()), &[]).unwrap();
        assert_eq!(sets[0].mireds, Some(344));
        let e = plan(&c, &LightAction::Preset("disco".into()), &[]).unwrap_err();
        assert!(e.contains("camera, evening"), "{e}");
        assert!(plan(&Config::default(), &LightAction::On, &[]).is_err());
    }
}
