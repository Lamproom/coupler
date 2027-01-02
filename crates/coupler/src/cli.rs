//! Command-line entry points.

use anyhow::{Result, anyhow};
use coupler_core::config::Config;
use coupler_core::drives::VolumeState;
use coupler_core::headset;
use coupler_core::model::{Device, Kind, Snapshot};
use coupler_core::protocol::{HeadsetAction, Lamp, LightAction, Reply, Request, Session, SubKind};
use coupler_core::store::Store;
use coupler_core::{now_ms, paths};
use std::io::Write;
use std::time::Duration;

pub const HELP: &str = "\
coupler: batteries, Bluetooth, USB drives and key lights for your bar, with a
lamp and a drawer

Usage:
  coupler devices [--kind KIND] [--json]
                                    every device: battery, charging, connected
                                    (ls is the same); KIND is mouse, headset,
                                    keyboard, controller, deck, lights or other
  coupler watch [--kind volume|phone] [--json]
                                    every device, volume, or phone, then a line
                                    per change
  coupler phones [--refresh] [--json]
                                    Android phone reachability, battery, screen,
                                    and adb port-5037 status
  coupler phone mirror [PHONE]      mirror a reachable phone with scrcpy
  coupler phone claim PHONE --holder NAME [--pid PID] [--ttl SPAN] [--json]
                                    hold an exclusive lease on a phone
  coupler phone release PHONE [--holder NAME] [--force]
                                    release a phone lease
  coupler phone run PHONE [--holder NAME] [--ttl SPAN] -- CMD [ARGS...]
                                    run a command with a lease, ANDROID_SERIAL,
                                    and ADB set
  coupler phone restart-adb         restart port 5037 using the SDK adb binary
  coupler volumes [--json]          removable drives, SD cards, and LUKS volumes
                                    (drives is the same)
  coupler drive mount ID [--ro]     mount a removable volume
  coupler drive eject [ID] [--lazy] [--quick]
                                    flush, unmount, lock, and power off/eject
  coupler drive unlock ID [--broker|--stdin]
                                    unlock an encrypted LUKS volume
  coupler drive lock ID             lock an unmounted LUKS container
  coupler drive handles ID [--json] list processes holding a mount open
  coupler light [on|off|toggle|PRESET]
                                    the key lights (no argument: their state)
  coupler headset [sidetone [LEVEL]|eq [PRESET]]
                                    the headset's sidetone, 0 (off) to 128, and
                                    its EQ preset: flat, bass, focus or smiley,
                                    or 0 to 3 (no value: what Coupler last set)
  coupler mat [auto|off|crimson|frost|amber|#RRGGBB|brightness [ZONE] N|left|right|logo N|balance L R [LOGO]|reset] [--json]
                                    the Corsair MM700 RGB doorway mat
  coupler camera [PRESET|reset|set CONTROL VALUE] [--json]
                                    V4L2 camera controls (Cam Link 4K)
  coupler scene [NAME|ls] [--json]  run or list declarative desk scenes
  coupler open [--view VIEW]        open Desk Rig Studio (rig, scenes, devices, camera)
  coupler connect DEVICE            connect a paired Bluetooth device, by id or
  coupler disconnect DEVICE         name (any part of it, any case)
  coupler forget DEVICE             remove a paired Bluetooth device from BlueZ
  coupler trust DEVICE [on|off]     set a paired Bluetooth device's Trusted flag
  coupler log [--since SPAN] [--limit N] [--json]
                                    connects and disconnects, newest first;
                                    SPAN is 45s, 30m, 2h, 1d or 2w
  coupler status [--json]           the lamp, low batteries, lights and drives
  coupler doctor [--json]           check config, daemon, Bluetooth, lights and
                                    drives
  coupler toggle [--center] [--tab TAB]
                                    open or close the drawer from the clicked lamp
  coupler show [--center] [--tab TAB] | hide
                                    open or close the drawer
  coupler bar [--lights [on|off]|--drives]
                                    a waybar module (prints JSON lines): the
                                    devices lamp, key lights lamp, or drives lamp
  coupler daemon                    run the daemon in the foreground
  coupler restart                   restart the daemon and the drawer
  coupler --version

Config: ~/.config/coupler/config.toml
History: ~/.local/state/coupler/history.db
";

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// The value after `--name` (or in `--name=value`).
fn option<'a>(args: &'a [String], name: &str) -> Result<Option<&'a str>> {
    for (i, a) in args.iter().enumerate() {
        if a == name {
            return args
                .get(i + 1)
                .map(|v| Some(v.as_str()))
                .ok_or_else(|| anyhow!("{name} needs a value"));
        }
        if let Some(v) = a.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

/// The words that are not flags or their values.
fn words<'a>(args: &'a [String], with_values: &[&str]) -> Vec<&'a str> {
    let mut out = vec![];
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if with_values.contains(&a.as_str()) {
            skip = true;
            continue;
        }
        if !a.starts_with("--") {
            out.push(a.as_str());
        }
    }
    out
}

pub fn run(args: &[String]) -> Result<i32> {
    let rest = args.get(1..).unwrap_or(&[]);
    match args.first().map(String::as_str) {
        None | Some("help" | "-h" | "--help") => {
            print!("{HELP}");
            Ok(0)
        }
        Some("-V" | "--version" | "version") => {
            println!("coupler {}", coupler_core::version());
            Ok(0)
        }
        Some("daemon") => crate::daemon::run(),
        Some("restart") => restart(),
        Some("bar") => bar(rest),
        Some(cmd @ ("toggle" | "show")) => open(cmd == "toggle", rest),
        Some("hide") => {
            if let Ok(s) = coupler_core::transport::connect() {
                let mut reader = std::io::BufReader::new(s);
                let r = coupler_core::protocol::request_on(&mut reader, &Request::Hide)?;
                if let Some(e) = r.error {
                    return Err(anyhow!(e));
                }
            }
            Ok(0)
        }
        Some("devices" | "ls" | "list") => devices(rest),
        Some("phones") => phones_cmd(rest),
        Some("phone") => phone_cmd(rest),
        Some("volumes" | "drives") => volumes(rest),
        Some("drive") => drive(rest),
        Some("_unlock-from-env") => unlock_from_env_cmd(rest),
        Some("watch") => watch(rest),
        Some("light" | "lights") => light(rest.first().map(String::as_str)),
        Some("headset") => headset(rest),
        Some("mat") => mat_cmd(rest),
        Some("camera" | "cam") => camera_cmd(rest),
        Some("scene" | "scenes") => scene_cmd(rest),
        Some("open") => open_studio(rest),
        Some(cmd @ ("connect" | "disconnect")) => connect(cmd == "connect", rest),
        Some("forget") => forget(rest),
        Some("trust") => trust(rest),
        Some("log") => log(rest),
        Some("status") => status(flag(rest, "--json")),
        Some("doctor") => doctor(flag(rest, "--json")),
        Some(other) => Err(anyhow!("unknown command `{other}` (try `coupler --help`)")),
    }
}

fn send(req: &Request) -> Result<Reply> {
    let r = coupler_core::protocol::request(req)?;
    match r.error {
        Some(e) => Err(anyhow!(e)),
        None => Ok(r),
    }
}

/// A snapshot from the daemon, starting it when it is not running.
fn snapshot() -> Result<Snapshot> {
    Ok(send_ensured(&Request::Snapshot)?
        .snapshot
        .map(|s| *s)
        .unwrap_or_default())
}

fn battery(d: &Device) -> String {
    match (d.battery_percent, d.charging, d.left_words()) {
        (Some(p), Some(true), _) => format!("{p}% charging"),
        (Some(p), _, Some(left)) => format!("{p}%, {left}"),
        (Some(p), _, None) => format!("{p}%"),
        (None, _, _) => String::new(),
    }
}

fn device_line(d: &Device) -> String {
    let state = if d.kind == Kind::Lights {
        match (d.connected, d.light) {
            (false, _) => "not answering".to_string(),
            (true, Some(l)) if l.on => format!(
                "on {}% {}K",
                l.brightness,
                coupler_core::config::kelvin(l.mireds)
            ),
            (true, _) => "off".to_string(),
        }
    } else if d.connected {
        battery(d)
    } else {
        "not connected".to_string()
    };
    format!(
        "{:<24} {:<10} {:<24} {}",
        d.name,
        d.kind.as_str(),
        state,
        d.id
    )
}

fn devices(args: &[String]) -> Result<i32> {
    let kinds: Option<Vec<Kind>> = match option(args, "--kind")? {
        Some(k) => Some(
            k.split(',')
                .map(|k| Kind::parse(k.trim()).ok_or_else(|| anyhow!("`{k}` is not a kind")))
                .collect::<Result<_>>()?,
        ),
        None => None,
    };
    let s = snapshot()?;
    let list: Vec<&Device> = s
        .devices
        .iter()
        .filter(|d| kinds.as_ref().is_none_or(|k| k.contains(&d.kind)))
        .collect();
    let mut out = std::io::stdout().lock();
    if flag(args, "--json") {
        let public: Vec<_> = list.iter().map(|d| d.public()).collect();
        writeln!(out, "{}", serde_json::to_string_pretty(&public)?)?;
        return Ok(0);
    }
    if list.is_empty() {
        writeln!(out, "No devices.")?;
    }
    for d in list {
        writeln!(out, "{}", device_line(d))?;
    }
    Ok(0)
}

/// `coupler watch`: every device, then a line per change, until the
/// daemon goes away (then it waits for it to come back). It never starts
/// the daemon itself.
fn watch(args: &[String]) -> Result<i32> {
    let json = flag(args, "--json");
    let sub_kind = match option(args, "--kind")? {
        None | Some("device" | "devices") => SubKind::Watch,
        Some("volume" | "volumes" | "drive" | "drives") => SubKind::WatchVolumes,
        Some("phone" | "phones") => SubKind::WatchPhones,
        Some(other) => {
            return Err(anyhow!(
                "--kind takes device, volume or phone, not `{other}`"
            ));
        }
    };
    let mut out = std::io::stdout().lock();
    let mut waiting = false;
    let mut heard = false;
    loop {
        match coupler_core::protocol::subscribe_raw(sub_kind, None) {
            Ok(lines) => {
                waiting = false;
                heard = true;
                for line in lines {
                    let Ok(line) = line else { break };
                    if json {
                        writeln!(out, "{line}")?;
                    } else if sub_kind == SubKind::WatchVolumes {
                        if let Ok(v) =
                            serde_json::from_str::<coupler_core::drives::PublicVolume>(&line)
                        {
                            let now = coupler_core::time::local(now_ms());
                            let mp = v.mount_point.as_deref().unwrap_or("-");
                            writeln!(
                                out,
                                "{:02}:{:02}:{:02} {} {} {}",
                                now.hour,
                                now.minute,
                                now.second,
                                v.label,
                                v.state.as_str(),
                                mp
                            )?;
                        }
                    } else if sub_kind == SubKind::WatchPhones {
                        if let Ok(p) = serde_json::from_str::<coupler_core::phones::Phone>(&line) {
                            let now = coupler_core::time::local(now_ms());
                            let batt = p
                                .battery_percent
                                .map(|b| format!(" {b}%"))
                                .unwrap_or_default();
                            let state = if p.removed {
                                "removed"
                            } else {
                                p.state.as_str()
                            };
                            writeln!(
                                out,
                                "{:02}:{:02}:{:02} {} {state}{batt}",
                                now.hour, now.minute, now.second, p.name
                            )?;
                        }
                    } else if let Ok(p) = serde_json::from_str::<coupler_core::model::Public>(&line)
                    {
                        let now = coupler_core::time::local(now_ms());
                        let state = match (p.connected, p.battery_percent, p.charging) {
                            (false, _, _) => "disconnected".to_string(),
                            (true, Some(b), Some(true)) => format!("connected {b}% charging"),
                            (true, Some(b), _) => format!("connected {b}%"),
                            (true, None, _) => "connected".to_string(),
                        };
                        writeln!(
                            out,
                            "{:02}:{:02}:{:02} {} {state}",
                            now.hour, now.minute, now.second, p.name
                        )?;
                    }
                    out.flush()?;
                }
            }
            // Never start a daemon from here: other programs run `watch`
            // as their child, and a daemon started by it would live and
            // die in their cgroup. Wait for the one systemd (or the bar)
            // starts.
            Err(_) if !waiting => {
                waiting = true;
                eprintln!(
                    "coupler: waiting for the daemon (systemctl --user start coupler.service)"
                );
            }
            Err(_) => {}
        }
        // Everything printed so far is out of date until it is back. No
        // `id`, so a reader of devices or volumes passes over it.
        if std::mem::take(&mut heard) && json {
            writeln!(out, "{}", serde_json::json!({"daemon": "away"}))?;
            out.flush()?;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn volumes(args: &[String]) -> Result<i32> {
    // Like `status`, this only reads: other programs run it to seed their
    // own view, and must not start a daemon by asking.
    let s = match send(&Request::Snapshot) {
        Ok(r) => r.snapshot.map(|s| *s).unwrap_or_default(),
        Err(_) if !coupler_core::transport::daemon_alive() => {
            return Err(anyhow!("the Coupler daemon is not running"));
        }
        Err(e) => return Err(e),
    };
    let mut out = std::io::stdout().lock();
    if flag(args, "--json") {
        let public: Vec<_> = s.volumes.iter().map(|v| v.public()).collect();
        writeln!(out, "{}", serde_json::to_string_pretty(&public)?)?;
        return Ok(0);
    }
    if s.volumes.is_empty() {
        writeln!(out, "No removable drives.")?;
        return Ok(0);
    }
    for v in &s.volumes {
        let mp = v.mount_point.as_deref().unwrap_or("-");
        let size = if v.size_bytes > 0 {
            coupler_core::drives::format_bytes(v.size_bytes)
        } else {
            "-".into()
        };
        let extra = match v.state {
            coupler_core::drives::VolumeState::EjectBlocked if !v.blockers.is_empty() => {
                format!(
                    " ({} open: {} PID {})",
                    v.blockers.len(),
                    v.blockers[0].app,
                    v.blockers[0].pid
                )
            }
            coupler_core::drives::VolumeState::Flushing => " (flushing)".into(),
            _ => String::new(),
        };
        writeln!(
            out,
            "{:<20} {:<16} {:<10} {:<24} {}{}",
            v.label,
            v.state.as_str(),
            size,
            mp,
            v.id,
            extra
        )?;
    }
    Ok(0)
}

fn drive(args: &[String]) -> Result<i32> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(anyhow!(
            "usage: coupler drive <mount|eject|unlock|lock|handles> ID [flags]"
        ));
    };
    let rest = &args[1..];
    let pos = words(rest, &[]);
    let id = pos.first().copied();
    match sub {
        "mount" => {
            let Some(id) = id else {
                return Err(anyhow!("usage: coupler drive mount ID [--ro]"));
            };
            let r = send_ensured(&Request::DriveMount {
                id: id.into(),
                read_only: flag(rest, "--ro"),
            })?;
            println!("{}", r.message.unwrap_or_else(|| "mounted".into()));
            Ok(0)
        }
        "eject" => {
            let quick = flag(rest, "--quick");
            let lazy = flag(rest, "--lazy");
            if id.is_none() && !quick {
                return Err(anyhow!(
                    "usage: coupler drive eject [ID] [--lazy] [--quick]"
                ));
            }
            let r = send_ensured(&Request::DriveEject {
                id: id.map(String::from),
                lazy,
                quick,
            })?;
            let msg = r.message.unwrap_or_else(|| "ejected".into());
            println!("{msg}");
            if msg.starts_with("flushing ") {
                let Some(target_id) = r.volume_id.as_deref() else {
                    return Err(anyhow!("daemon did not return a volume id for eject"));
                };
                let check_final = |v: &coupler_core::drives::PublicVolume| -> Result<i32> {
                    if v.removed {
                        println!("{} removed", v.label);
                        return Ok(0);
                    }
                    println!("{} {}", v.label, v.state.as_str());
                    match v.state {
                        coupler_core::drives::VolumeState::Unmounted
                        | coupler_core::drives::VolumeState::Locked => Ok(0),
                        _ => Err(anyhow!(
                            "eject failed for {}: {}",
                            v.label,
                            v.state.as_str()
                        )),
                    }
                };
                use std::io::BufRead;
                let mut reader = coupler_core::protocol::subscribe_raw_timeout(
                    SubKind::WatchVolumes,
                    None,
                    Some(Duration::from_secs(2)),
                )?;
                // Check snapshot right after subscribing so a drive that finished
                // or disappeared between DriveEject and subscribe never hangs.
                let snap = snapshot()?;
                match snap.volumes.iter().find(|v| v.id == target_id) {
                    None => {
                        println!("{target_id} removed");
                        return Ok(0);
                    }
                    Some(v) if !matches!(v.state, coupler_core::drives::VolumeState::Flushing) => {
                        return check_final(&v.public());
                    }
                    Some(_) => {}
                }
                let deadline = std::time::Instant::now() + Duration::from_secs(1800);
                let mut buf = String::new();
                loop {
                    if std::time::Instant::now() >= deadline {
                        return Err(anyhow!("timed out waiting for eject of {target_id}"));
                    }
                    match reader.read_line(&mut buf) {
                        Ok(0) => {
                            return Err(anyhow!("daemon closed stream while flushing {target_id}"));
                        }
                        Ok(_) => {}
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => {
                            return Err(anyhow!(
                                "lost connection waiting for eject of {target_id}"
                            ));
                        }
                    }
                    if !buf.ends_with('\n') {
                        continue;
                    }
                    let parsed =
                        serde_json::from_str::<coupler_core::drives::PublicVolume>(buf.trim_end());
                    buf.clear();
                    let Ok(v) = parsed else {
                        continue;
                    };
                    if v.id != target_id {
                        continue;
                    }
                    if v.removed || !matches!(v.state, coupler_core::drives::VolumeState::Flushing)
                    {
                        return check_final(&v);
                    }
                }
            }
            Ok(0)
        }
        "lock" => {
            let Some(id) = id else {
                return Err(anyhow!("usage: coupler drive lock ID"));
            };
            let r = send_ensured(&Request::DriveLock { id: id.into() })?;
            println!("{}", r.message.unwrap_or_else(|| "locked".into()));
            Ok(0)
        }
        "unlock" => {
            let Some(id) = id else {
                return Err(anyhow!("usage: coupler drive unlock ID [--broker|--stdin]"));
            };
            let use_broker = flag(rest, "--broker");
            let passphrase = if flag(rest, "--stdin") {
                let mut buf = String::new();
                std::io::stdin().read_line(&mut buf)?;
                while buf.ends_with('\n') || buf.ends_with('\r') {
                    buf.pop();
                }
                Some(coupler_core::drives::SecretString::new(buf))
            } else if !use_broker {
                let mut pw = read_passphrase_tty(&format!("Passphrase for {id}: "))?;
                while pw.ends_with('\n') || pw.ends_with('\r') {
                    pw.pop();
                }
                Some(coupler_core::drives::SecretString::new(pw))
            } else {
                None
            };
            let r = send_ensured(&Request::DriveUnlock {
                id: id.into(),
                passphrase,
                use_broker,
            })?;
            println!("{}", r.message.unwrap_or_else(|| "unlocked".into()));
            Ok(0)
        }
        "handles" => {
            let Some(id) = id else {
                return Err(anyhow!("usage: coupler drive handles ID [--json]"));
            };
            let r = send_ensured(&Request::DriveHandles { id: id.into() })?;
            let mut out = std::io::stdout().lock();
            if flag(rest, "--json") {
                writeln!(out, "{}", serde_json::to_string_pretty(&r.handles)?)?;
                return Ok(0);
            }
            if r.handles.is_empty() {
                writeln!(out, "No open handles.")?;
                return Ok(0);
            }
            for h in &r.handles {
                writeln!(
                    out,
                    "PID {:<7} {:<16} {:<8} {}",
                    h.pid,
                    h.app,
                    h.kind.short_label(),
                    h.path
                )?;
            }
            Ok(0)
        }
        other => Err(anyhow!("unknown drive command `{other}`")),
    }
}

fn read_passphrase_tty(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let fd = libc::STDIN_FILENO;
    let is_tty = unsafe { libc::isatty(fd) } == 1;
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    let restored = if is_tty && unsafe { libc::tcgetattr(fd, &mut old) } == 0 {
        let mut raw = old;
        raw.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) == 0 }
    } else {
        false
    };
    let mut buf = String::new();
    let res = std::io::stdin().read_line(&mut buf);
    if restored {
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, &old);
        }
        eprintln!();
    }
    res?;
    Ok(buf)
}

fn unlock_from_env_cmd(args: &[String]) -> Result<i32> {
    let Some(secret_var) = args.first() else {
        return Err(anyhow!("missing secret var name"));
    };
    let Some(obj_path) = args.get(1) else {
        return Err(anyhow!("missing object path"));
    };
    let mut read_only = false;
    let mut started_file: Option<&str> = None;
    let mut it = args[2..].iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--read-only" => read_only = true,
            "--started-file" => started_file = it.next().map(String::as_str),
            _ => {}
        }
    }
    crate::drives::unlock_from_env(secret_var, obj_path, read_only, started_file)?;
    Ok(0)
}

fn light(arg: Option<&str>) -> Result<i32> {
    let action = match arg {
        None | Some("status") => {
            let s = snapshot()?;
            let l = &s.lights;
            if l.configured == 0 {
                println!("No lights in ~/.config/coupler/config.toml.");
                return Ok(0);
            }
            let state = match (l.reachable, l.on, &l.preset) {
                (0, _, _) => "not answering".to_string(),
                (_, true, Some(p)) => format!("on ({p})"),
                (_, true, None) => "on".into(),
                (_, false, _) => "off".into(),
            };
            println!("lights {state}");
            for d in s.devices.iter().filter(|d| d.kind == Kind::Lights) {
                println!("  {}", device_line(d));
            }
            if !l.presets.is_empty() {
                println!("presets:");
                for p in &l.presets {
                    let mark = if l.default_preset.as_deref() == Some(p.name.as_str()) {
                        " (default)"
                    } else {
                        ""
                    };
                    println!("  {:<12} {}{mark}", p.name, p.summary);
                }
            }
            return Ok(0);
        }
        Some("on") => LightAction::On,
        Some("off") => LightAction::Off,
        Some("toggle") => LightAction::Toggle,
        Some(p) => LightAction::Preset(p.to_string()),
    };
    let r = send_ensured(&Request::Light { action })?;
    println!("lights {}", r.message.unwrap_or_default());
    Ok(0)
}

/// What `coupler headset ...` asks: a change, or (`None`) to read one of the
/// settings or both.
#[derive(Debug, PartialEq)]
enum HeadsetAsk {
    Set(HeadsetAction),
    Sidetone,
    Eq,
    Both,
}

fn headset_ask(args: &[String]) -> Result<HeadsetAsk> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(match args[..] {
        [] | ["get" | "status"] => HeadsetAsk::Both,
        ["sidetone"] | ["sidetone", "get"] => HeadsetAsk::Sidetone,
        ["eq"] | ["eq", "get"] => HeadsetAsk::Eq,
        ["sidetone", v] => HeadsetAsk::Set(HeadsetAction::Sidetone(
            headset::parse_sidetone(v).map_err(|e| anyhow!(e))?,
        )),
        ["eq", v] => HeadsetAsk::Set(HeadsetAction::Eq(
            headset::parse_eq(v).map_err(|e| anyhow!(e))?,
        )),
        _ => {
            return Err(anyhow!(
                "usage: coupler headset [sidetone [0..128]|eq [0..3|flat|bass|focus|smiley]]"
            ));
        }
    })
}

/// `coupler headset`: the headset cannot say what it is set to, so reading
/// prints what Coupler last set.
fn headset(args: &[String]) -> Result<i32> {
    let ask = headset_ask(args)?;
    if let HeadsetAsk::Set(action) = ask {
        let r = send_ensured(&Request::Headset { action })?;
        println!("{}", r.message.unwrap_or_default());
        return Ok(0);
    }
    let s = snapshot()?;
    let Some(d) = s.device(&headset::device_id()) else {
        return Err(anyhow!("no headset base station has been seen"));
    };
    let Some(t) = d.tuning else {
        return Err(anyhow!(
            "sidetone and EQ need headsetcontrol, which is not installed"
        ));
    };
    let sidetone = t
        .sidetone
        .map_or("not set yet".into(), headset::sidetone_words);
    let eq = t.eq.map_or("not set yet".into(), headset::eq_words);
    match ask {
        HeadsetAsk::Sidetone => println!("sidetone {sidetone}"),
        HeadsetAsk::Eq => println!("eq {eq}"),
        _ => {
            println!("{}", device_line(d));
            println!("  {:<10}{sidetone}", "sidetone");
            println!("  {:<10}{eq}", "eq");
        }
    }
    Ok(0)
}

/// The device `query` names: its id, else the one name that contains it.
pub fn pick<'a>(devices: &'a [Device], query: &str) -> Result<&'a Device> {
    if let Some(d) = devices.iter().find(|d| d.id == query) {
        return Ok(d);
    }
    let q = query.to_lowercase();
    let found: Vec<&Device> = devices
        .iter()
        .filter(|d| d.address.is_some() && d.name.to_lowercase().contains(&q))
        .collect();
    match found.as_slice() {
        [d] => Ok(d),
        [] => Err(anyhow!(
            "no Bluetooth device matches `{query}` (see `coupler devices`)"
        )),
        many => Err(anyhow!(
            "`{query}` matches {}; say which",
            many.iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn connect(on: bool, args: &[String]) -> Result<i32> {
    let query = words(args, &[]).join(" ");
    if query.is_empty() {
        return Err(anyhow!(
            "usage: coupler {} DEVICE",
            if on { "connect" } else { "disconnect" }
        ));
    }
    let s = snapshot()?;
    let d = pick(&s.devices, &query)?;
    let id = d.id.clone();
    send(&if on {
        Request::Connect { id }
    } else {
        Request::Disconnect { id }
    })?;
    println!(
        "{} {}",
        d.name,
        if on { "connected" } else { "disconnected" }
    );
    Ok(0)
}

fn forget(args: &[String]) -> Result<i32> {
    let query = words(args, &[]).join(" ");
    if query.is_empty() {
        return Err(anyhow!("usage: coupler forget DEVICE"));
    }
    let s = snapshot()?;
    let d = pick(&s.devices, &query)?;
    let (id, name) = (d.id.clone(), d.name.clone());
    send(&Request::Forget { id })?;
    println!("forgot {name}");
    Ok(0)
}

fn trust(args: &[String]) -> Result<i32> {
    let parts = words(args, &[]);
    let Some((&last, rest)) = parts.split_last() else {
        return Err(anyhow!("usage: coupler trust DEVICE [on|off]"));
    };
    let (trusted, query) = match last {
        "on" | "true" => (true, rest.join(" ")),
        "off" | "false" => (false, rest.join(" ")),
        _ => (true, parts.join(" ")),
    };
    if query.is_empty() {
        return Err(anyhow!("usage: coupler trust DEVICE [on|off]"));
    }
    let s = snapshot()?;
    let d = pick(&s.devices, &query)?;
    let (id, name) = (d.id.clone(), d.name.clone());
    send(&Request::SetTrusted { id, trusted })?;
    println!("{name} {}", if trusted { "trusted" } else { "untrusted" });
    Ok(0)
}

/// `coupler log`: reads the history file itself, so it works while the
/// daemon is down.
fn log(args: &[String]) -> Result<i32> {
    let since = match option(args, "--since")? {
        Some(s) => now_ms().saturating_sub(
            coupler_core::time::parse_span(s)
                .ok_or_else(|| anyhow!("`{s}` is not a span such as 30m, 2h or 1d"))?,
        ),
        None => 0,
    };
    let limit = match option(args, "--limit")? {
        Some(n) => n
            .parse()
            .map_err(|_| anyhow!("--limit takes a number, not `{n}`"))?,
        None => 30,
    };
    let events = match Store::open_read(&paths::db_file())? {
        Some(store) => store.events(since, limit)?,
        None => vec![],
    };
    let mut out = std::io::stdout().lock();
    if flag(args, "--json") {
        let list: Vec<serde_json::Value> = events
            .iter()
            .map(|e| {
                serde_json::json!({
                    "id": e.device,
                    "name": e.name,
                    "what": e.what,
                    "time": coupler_core::time::rfc3339(e.at),
                    "at": e.at,
                })
            })
            .collect();
        writeln!(out, "{}", serde_json::to_string_pretty(&list)?)?;
        return Ok(0);
    }
    if events.is_empty() {
        writeln!(out, "Nothing connected or disconnected yet.")?;
    }
    let now = now_ms();
    for e in &events {
        writeln!(
            out,
            "{:<17} {:<24} {}",
            coupler_core::time::stamp(now, e.at),
            e.name,
            e.what
        )?;
    }
    Ok(0)
}

fn status(json: bool) -> Result<i32> {
    let s = match send(&Request::Snapshot) {
        Ok(r) => r.snapshot.map(|s| *s).unwrap_or_default(),
        Err(_) if !coupler_core::transport::daemon_alive() => {
            if json {
                println!("null");
            } else {
                println!("The Coupler daemon is not running.");
            }
            return Ok(1);
        }
        Err(e) => return Err(e),
    };
    let lamp = s.lamp.as_deref().and_then(|id| s.device(id));
    if json {
        println!("{}", serde_json::to_string_pretty(&s.public_status())?);
        return Ok(0);
    }
    println!("{:<12}{}", "lamp", s.level.as_str());
    if let Some(d) = lamp {
        println!("{:<12}{} {}", "lowest", d.name, battery(d));
    }
    println!("{:<12}{}", "need charge", s.low());
    println!(
        "{:<12}{}",
        "bluetooth",
        match s.bluetooth {
            Some(true) => "on",
            Some(false) => "off",
            None => "not running",
        }
    );
    if s.lights.configured > 0 {
        println!(
            "{:<12}{}",
            "lights",
            match (s.lights.reachable, s.lights.on) {
                (0, _) => "not answering",
                (_, true) => "on",
                (_, false) => "off",
            }
        );
    }
    for (i, v) in s.volumes.iter().enumerate() {
        let mut what = format!("{} {}", v.label, v.state.label());
        if let Some(mp) = &v.mount_point {
            what.push_str(&format!(" at {mp}"));
        }
        if let Some(e) = v.error.as_ref().filter(|_| v.state == VolumeState::Error) {
            what.push_str(&format!(": {e}"));
        }
        println!("{:<12}{what}", if i == 0 { "drives" } else { "" });
    }
    if let Some(m) = &s.phones.adb_mismatch {
        println!(
            "{:<12}adb mismatch: running {}, expected {}",
            "phones", m.running, m.expected
        );
    }
    for (i, p) in s.phones.phones.iter().enumerate() {
        let mut bits = vec![p.state.as_str().to_string()];
        let tr = p.transport.label();
        if !tr.is_empty() {
            bits.push(tr.into());
        }
        if let Some(b) = p.battery_percent {
            bits.push(format!("{b}%"));
        }
        if let Some(sc) = p.screen {
            bits.push(sc.label().into());
        }
        if let Some(l) = &p.locked_by {
            bits.push(format!("held by {}", l.holder));
        }
        let label = if i == 0 && s.phones.adb_mismatch.is_none() {
            "phones"
        } else {
            ""
        };
        println!("{:<12}{} ({})", label, p.name, bits.join(", "));
    }
    Ok(0)
}

fn doctor(json: bool) -> Result<i32> {
    let mut checks = Vec::new();
    let cfg_path = paths::config_file();
    let (cfg, err) = Config::load();
    if cfg_path.exists() {
        match err {
            None => checks.push(("config", "ok", cfg_path.display().to_string())),
            Some(e) => checks.push(("config", "fail", e)),
        }
    } else {
        checks.push(("config", "info", "no config file, using defaults".into()));
    }
    match send(&Request::Snapshot) {
        Ok(r) => {
            let s = r.snapshot.map(|s| *s).unwrap_or_default();
            checks.push((
                "daemon",
                "ok",
                format!("running (lamp={})", s.level.as_str()),
            ));
            checks.push((
                "bluetooth",
                match s.bluetooth {
                    Some(true) => "ok",
                    Some(false) => "warn",
                    None => "info",
                },
                match s.bluetooth {
                    Some(true) => "on",
                    Some(false) => "off",
                    None => "not running",
                }
                .into(),
            ));
            if let Some(a) = &s.adapter {
                use coupler_core::model::AdapterState;
                let (lvl, detail) = match a.state {
                    AdapterState::Healthy => (
                        "ok",
                        match &a.hci {
                            Some(h) if a.label != *h => format!("{} ({h})", a.label),
                            Some(h) => h.clone(),
                            None => a.label.clone(),
                        },
                    ),
                    AdapterState::Off => ("warn", format!("{} powered off", a.label)),
                    AdapterState::Missing => ("warn", "no controller found".into()),
                    AdapterState::FirmwareStuck => (
                        "fail",
                        a.detail
                            .clone()
                            .unwrap_or_else(|| "UB500 firmware stuck".into()),
                    ),
                    AdapterState::OnboardConflict => (
                        "warn",
                        a.detail
                            .clone()
                            .unwrap_or_else(|| "onboard MediaTek active".into()),
                    ),
                };
                checks.push(("adapter", lvl, detail));
                if let Some(off) = a.autosuspend_off {
                    checks.push((
                        "btusb-autosuspend",
                        if off { "ok" } else { "warn" },
                        if off { "off" } else { "on" }.into(),
                    ));
                }
            }
            for d in &s.devices {
                if (d.connected || d.bt_connected == Some(true))
                    && d.transport == Some(coupler_core::model::LinkTransport::Classic)
                    && d.link_role == Some(coupler_core::model::LinkRole::Peripheral)
                {
                    checks.push((
                        "link-role",
                        "warn",
                        format!(
                            "{} is PERIPHERAL on a Classic link (may stutter{})",
                            d.name,
                            if s.adapter.as_ref().is_some_and(|a| a.can_force_central) {
                                "; run bt-force-central"
                            } else {
                                ""
                            }
                        ),
                    ));
                }
            }
            if let Some(d) = s.device(&headset::device_id()) {
                checks.push(match d.tuning {
                    Some(_) => (
                        "headset",
                        "ok",
                        "headsetcontrol sets sidetone and EQ".into(),
                    ),
                    None => (
                        "headset",
                        "info",
                        "install headsetcontrol to set sidetone and EQ".into(),
                    ),
                });
            }
            if s.lights.configured > 0 {
                checks.push((
                    "lights",
                    if s.lights.reachable > 0 { "ok" } else { "warn" },
                    format!("{}/{} reachable", s.lights.reachable, s.lights.configured),
                ));
            }
            if s.flushing_drives() > 0 {
                checks.push((
                    "drives-flush",
                    "warn",
                    format!("{} drive(s) flushing writes", s.flushing_drives()),
                ));
            }
            if cfg.mat.enabled {
                if let Some(err) = &s.mat.permission_error {
                    checks.push(("mm700", "fail", err.clone()));
                } else if s.mat.present {
                    checks.push((
                        "mm700",
                        "ok",
                        format!("{} ({}, {}%)", s.mat.name, s.mat.reason, s.mat.brightness),
                    ));
                } else if crate::mm700::find(std::path::Path::new(crate::mm700::SYS)).is_some() {
                    checks.push((
                        "mm700",
                        "warn",
                        "detected but not open (check 62-coupler-mm700.rules)".into(),
                    ));
                } else {
                    checks.push(("mm700", "info", "not plugged in".into()));
                }
            }
            if cfg.camera.enabled {
                if !s.camera.tool_available {
                    checks.push((
                        "camera",
                        "warn",
                        "v4l2-ctl not found (install v4l-utils)".into(),
                    ));
                } else if s.camera.present {
                    let dev = s.camera.device.as_deref().unwrap_or("/dev/video?");
                    checks.push((
                        "camera",
                        "ok",
                        format!(
                            "{} at {} ({} controls)",
                            s.camera.name,
                            dev,
                            s.camera.controls.len()
                        ),
                    ));
                } else {
                    checks.push((
                        "camera",
                        "info",
                        "no V4L2 camera with controls found".into(),
                    ));
                }
            }
            if cfg.phones.enabled {
                if let Some(m) = &s.phones.adb_mismatch {
                    checks.push((
                        "phones-adb",
                        "warn",
                        format!(
                            "port 5037 owned by {}, expected {} (run `coupler phone restart-adb`)",
                            m.running, m.expected
                        ),
                    ));
                } else if let Some(adb) = &s.phones.adb_path {
                    checks.push(("phones-adb", "ok", adb.clone()));
                } else {
                    checks.push(("phones-adb", "warn", "adb not found".into()));
                }
                let ready = s.phones.phones.iter().filter(|p| p.reachable).count();
                let total = s.phones.phones.len();
                let detail = match (&s.phones.error, total) {
                    (Some(err), _) => err.clone(),
                    (None, 0) => "no Android phones seen or configured".into(),
                    (None, _) => format!("{ready}/{total} reachable"),
                };
                let lvl = if s.phones.error.is_some() {
                    "warn"
                } else if ready > 0 {
                    "ok"
                } else {
                    "info"
                };
                checks.push(("phones", lvl, detail));
                checks.push((
                    "scrcpy",
                    if s.phones.scrcpy_available {
                        "ok"
                    } else {
                        "info"
                    },
                    if s.phones.scrcpy_available {
                        "available".into()
                    } else {
                        "not installed (optional for Mirror)".into()
                    },
                ));
            }
            if cfg.deck.enabled
                && let Some(peer) = cfg
                    .deck
                    .peer
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
            {
                let id = coupler_core::deck::device_id(peer);
                checks.push(match s.device(&id).filter(|d| d.connected) {
                    Some(d) => {
                        let batt = match (d.battery_percent, d.charging) {
                            (Some(p), Some(true)) => format!(" {p}% charging"),
                            (Some(p), _) => format!(" {p}%"),
                            (None, _) => String::new(),
                        };
                        ("deck", "ok", format!("{}{batt}", d.name))
                    }
                    None => ("deck", "info", format!("{peer} offline")),
                });
            }
        }
        Err(_) if !coupler_core::transport::daemon_alive() => {
            checks.push(("daemon", "fail", "not running".into()));
        }
        Err(e) => checks.push(("daemon", "fail", format!("unreachable: {e}"))),
    }
    match Store::open_read(&paths::db_file()) {
        Ok(Some(_)) => checks.push(("history", "ok", paths::tilde(&paths::db_file()))),
        Ok(None) => checks.push(("history", "info", "nothing recorded yet".into())),
        Err(e) => checks.push(("history", "warn", format!("not kept: {e:#}"))),
    }
    if cfg.drives.enabled {
        drive_checks(&mut checks);
    }
    if cfg.mat.enabled {
        if std::path::Path::new("/etc/udev/rules.d/62-coupler-mm700.rules").exists() {
            checks.push((
                "mm700-udev-rule",
                "ok",
                "/etc/udev/rules.d/62-coupler-mm700.rules".into(),
            ));
        } else {
            checks.push((
                "mm700-udev-rule",
                "info",
                "62-coupler-mm700.rules not installed (needed for MM700 RGB hidraw access)".into(),
            ));
        }
    }
    let ok = !checks.iter().any(|(_, lvl, _)| *lvl == "fail");
    if json {
        let items: Vec<_> = checks
            .iter()
            .map(|(n, l, d)| serde_json::json!({ "name": n, "level": l, "detail": d }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "ok": ok, "checks": items }))?
        );
    } else {
        for (n, l, d) in &checks {
            println!("{l:<4} {n}: {d}");
        }
    }
    Ok(if ok { 0 } else { 1 })
}

/// What removable drives need from the system (files only).
fn drive_checks(checks: &mut Vec<(&'static str, &'static str, String)>) {
    if std::path::Path::new("/etc/udev/rules.d/60-udisks2-media.rules").exists() {
        checks.push((
            "udisks2-media-rule",
            "ok",
            "/etc/udev/rules.d/60-udisks2-media.rules".into(),
        ));
    } else {
        checks.push((
            "udisks2-media-rule",
            "info",
            "optional 60-udisks2-media.rules not installed (drives mount under /run/media)".into(),
        ));
    }
    if std::path::Path::new("/etc/udev/rules.d/61-udisks2-bdi-limit.rules").exists() {
        checks.push((
            "udisks2-bdi-limit",
            "ok",
            "/etc/udev/rules.d/61-udisks2-bdi-limit.rules".into(),
        ));
    } else {
        checks.push((
            "udisks2-bdi-limit",
            "info",
            "optional 61-udisks2-bdi-limit.rules not installed".into(),
        ));
    }
    let udisks_ok = std::path::Path::new("/usr/lib/udisks2/udisksd").exists()
        || std::path::Path::new("/usr/bin/udisksctl").exists();
    checks.push((
        "udisks2",
        if udisks_ok { "ok" } else { "warn" },
        if udisks_ok {
            "available".into()
        } else {
            "udisks2 not found".into()
        },
    ));
}

/// Asks the daemon to quit and waits until it is gone.
fn stop_daemon() -> bool {
    use std::io::{BufRead, BufReader};
    let Ok(mut s) =
        coupler_core::transport::connect_to(&paths::socket_path(), Some(Duration::from_secs(2)))
    else {
        return true;
    };
    let line = serde_json::to_string(&Request::Quit).unwrap_or_default();
    if writeln!(s, "{line}").is_err() {
        return true;
    }
    let mut lines = BufReader::new(s).lines();
    let ok = match lines.next() {
        Some(Ok(reply)) => serde_json::from_str::<Reply>(&reply).is_ok_and(|r| r.ok),
        _ => true,
    };
    ok && lines.all(|l| l.is_ok())
}

/// The daemon runs under systemd when its unit is active. A development
/// build (its own runtime folder) never touches the installed unit.
fn under_systemd() -> bool {
    !dev_build() && systemctl_quiet("is-active")
}

/// systemd owns the daemon when its unit is enabled or running: clients
/// then ask systemd to start it instead of starting one themselves.
fn systemd_owns() -> bool {
    !dev_build() && (systemctl_quiet("is-enabled") || systemctl_quiet("is-active"))
}

fn dev_build() -> bool {
    paths::private_runtime()
}

fn systemctl_quiet(verb: &str) -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "--quiet", verb, "coupler.service"])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn restart() -> Result<i32> {
    if under_systemd() {
        let ok = std::process::Command::new("systemctl")
            .args(["--user", "restart", "coupler.service"])
            .status()?
            .success();
        if !ok {
            return Err(anyhow!("systemctl --user restart coupler.service failed"));
        }
        println!("coupler: restarted coupler.service");
        return Ok(0);
    }
    if !stop_daemon() {
        return Err(anyhow!("the running daemon did not quit"));
    }
    start_daemon()?;
    println!("coupler: daemon restarted");
    Ok(0)
}

/// Starts the daemon in the background when it is not running. One whose
/// binary an upgrade replaced is swapped for the new one first. When
/// systemd owns the daemon (coupler.service is enabled), systemd starts it,
/// so it never lands in the caller's cgroup (waybar's, or Points' when it
/// runs `coupler watch`) and the unit never finds a stray daemon.
fn ensure_daemon() -> Result<()> {
    use coupler_core::protocol::Probe;
    match coupler_core::protocol::probe(Duration::from_secs(1)) {
        Probe::Ready(_) | Probe::Unresponsive => return Ok(()),
        Probe::Stale => {
            if systemd_owns() {
                return systemctl_and_wait("restart");
            }
            if !stop_daemon() {
                return Ok(());
            }
            return start_daemon();
        }
        Probe::Down => {}
    }
    if systemd_owns() {
        return systemctl_and_wait("start");
    }
    start_daemon()
}

/// Probes with Ping first and reuses that socket for `req` when the daemon
/// is already running and current, avoiding `systemctl` and extra connects.
fn send_ensured(req: &Request) -> Result<Reply> {
    use coupler_core::protocol::Probe;
    match coupler_core::protocol::probe(Duration::from_secs(1)) {
        Probe::Ready(mut reader) => {
            let r = coupler_core::protocol::request_on(&mut reader, req)?;
            return match r.error {
                Some(e) => Err(anyhow!(e)),
                None => Ok(r),
            };
        }
        Probe::Stale => {
            if systemd_owns() {
                systemctl_and_wait("restart")?;
            } else if stop_daemon() {
                start_daemon()?;
            }
        }
        Probe::Down => {
            if systemd_owns() {
                systemctl_and_wait("start")?;
            } else {
                start_daemon()?;
            }
        }
        Probe::Unresponsive => {}
    }
    send(req)
}

/// `systemctl --user ACTION coupler.service`, then waits until the daemon
/// answers.
fn systemctl_and_wait(action: &str) -> Result<()> {
    let ok = std::process::Command::new("systemctl")
        .args(["--user", action, "coupler.service"])
        .status()?
        .success();
    if !ok {
        return Err(anyhow!("systemctl --user {action} coupler.service failed"));
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline {
        if daemon_answers() {
            std::thread::sleep(Duration::from_millis(300));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(anyhow!(
        "coupler.service did not answer; see journalctl --user -u coupler.service"
    ))
}

fn daemon_answers() -> bool {
    coupler_core::protocol::request_within(&Request::Ping, Duration::from_millis(500)).is_ok()
}

/// Starts a daemon in its own session and waits until one answers.
fn start_daemon() -> Result<()> {
    use std::os::unix::process::CommandExt;
    // Another program's test run with a runtime folder of its own is not
    // asking for a second daemon that mounts drives and switches lights.
    if paths::private_runtime() && std::env::var_os("COUPLER_RUNTIME_DIR").is_none() {
        return Err(anyhow!(
            "no daemon at {}, and XDG_RUNTIME_DIR is not your session's (run `coupler daemon` to start one there)",
            paths::socket_path().display()
        ));
    }
    let exe = paths::exe().ok_or_else(|| anyhow!("cannot find the coupler binary"))?;
    let log = paths::daemon_log();
    let spawn = || -> Result<std::process::Child> {
        let out = paths::open_log(&log)?;
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out);
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        Ok(cmd.spawn()?)
    };
    let mut child = spawn()?;
    let mut tries = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        if daemon_answers() {
            std::thread::spawn(move || child.wait());
            // The sources report within moments of the start.
            std::thread::sleep(Duration::from_millis(300));
            return Ok(());
        }
        // Another daemon held the lock as it quit: try again, a few times.
        if let Ok(Some(status)) = child.try_wait() {
            tries += 1;
            if status.code() != Some(coupler_core::transport::ALREADY_RUNNING) || tries > 3 {
                break;
            }
            child = spawn()?;
        }
    }
    Err(anyhow!("the daemon did not start; see {}", log.display()))
}

/// Reads waybar's layout only when a compositor needs a `BarHint` (sway, niri).
fn anchor(namespace: &str, center: bool) -> Option<bar_anchor::Anchor> {
    if !center && let Some(a) = bar_anchor::handoff::read_click(false) {
        return Some(a);
    }
    let hint = if bar_anchor::compositor_kind() == Some(bar_anchor::Compositor::Hyprland) {
        bar_anchor::BarHint::default()
    } else {
        coupler_core::waybar::load_layout()
            .unwrap_or_default()
            .hint()
    };
    bar_anchor::anchor(namespace, hint, center)
}

fn open_studio(args: &[String]) -> Result<i32> {
    let view = option(args, "--view")?.map(String::from);
    let session = Session::current();
    send_ensured(&Request::Open { view, session })?;
    Ok(0)
}

fn parse_pct(s: &str, what: &str) -> Result<u8> {
    let v: u8 = s
        .trim_end_matches('%')
        .parse()
        .map_err(|_| anyhow!("{what} must be 0 to 100, not `{s}`"))?;
    if v > 100 {
        return Err(anyhow!("{what} must be 0 to 100"));
    }
    Ok(v)
}

fn mat_cmd(args: &[String]) -> Result<i32> {
    use coupler_core::mm700::{self, MatAction, MatZone, ZoneBrightness};
    let json = flag(args, "--json");
    let pos = words(args, &[]);
    if pos.is_empty() {
        let s = snapshot()?;
        if json {
            println!("{}", serde_json::to_string_pretty(&s.mat)?);
        } else {
            let state = if !s.mat.present {
                "not connected".to_string()
            } else {
                let trim = if s.mat.zone_brightness.is_flat() {
                    String::new()
                } else {
                    format!(
                        ", L {}% R {}% logo {}%",
                        s.mat.zone_brightness.left,
                        s.mat.zone_brightness.right,
                        s.mat.zone_brightness.logo
                    )
                };
                format!(
                    "{} ({}, {}%{})",
                    s.mat.zones.left.hex(),
                    s.mat.reason,
                    s.mat.brightness,
                    trim
                )
            };
            println!("mat: {state}");
            if let Some(err) = &s.mat.permission_error {
                println!("permission: {err}");
            }
        }
        return Ok(0);
    }
    let action = match pos.as_slice() {
        ["auto"] => MatAction::Auto,
        ["off"] => MatAction::Off,
        ["brightness", n] => MatAction::Brightness(parse_pct(n, "brightness")?),
        ["brightness", z, n] => MatAction::ZoneBrightness {
            zone: MatZone::parse(z).map_err(|e| anyhow!(e))?,
            brightness: parse_pct(n, z)?,
        },
        [z @ ("left" | "l" | "right" | "r" | "logo"), n] => MatAction::ZoneBrightness {
            zone: MatZone::parse(z).map_err(|e| anyhow!(e))?,
            brightness: parse_pct(n, z)?,
        },
        ["balance", "reset"] => MatAction::Balance(ZoneBrightness::default()),
        ["balance", l, r] => {
            let r = parse_pct(r, "right")?;
            MatAction::Balance(ZoneBrightness {
                left: parse_pct(l, "left")?,
                right: r,
                logo: r,
            })
        }
        ["balance", l, r, logo] => MatAction::Balance(ZoneBrightness {
            left: parse_pct(l, "left")?,
            right: parse_pct(r, "right")?,
            logo: parse_pct(logo, "logo")?,
        }),
        [color] => {
            let rgb = mm700::parse_color(color).map_err(|e| anyhow!(e))?;
            if rgb.is_off() {
                MatAction::Off
            } else {
                MatAction::Color(rgb)
            }
        }
        _ => {
            return Err(anyhow!(
                "usage: coupler mat [auto|off|crimson|frost|amber|#RRGGBB|brightness [ZONE] N|left|right|logo N|balance L R [LOGO]|reset] [--json]"
            ));
        }
    };
    let r = send_ensured(&Request::Mat { action })?;
    println!("{}", r.message.unwrap_or_else(|| "updated".into()));
    Ok(0)
}

fn camera_cmd(args: &[String]) -> Result<i32> {
    use coupler_core::camera::CameraAction;
    let json = flag(args, "--json");
    let pos = words(args, &[]);
    if pos.is_empty() {
        let s = snapshot()?;
        if json {
            println!("{}", serde_json::to_string_pretty(&s.camera)?);
        } else if !s.camera.present {
            println!(
                "camera: {}",
                s.camera.error.as_deref().unwrap_or("not detected")
            );
        } else {
            let dev = s.camera.device.as_deref().unwrap_or("-");
            let active = s
                .camera
                .active_preset
                .as_deref()
                .map(|p| format!(" (preset {p})"))
                .unwrap_or_default();
            println!("camera: {} at {dev}{active}", s.camera.name);
            for c in &s.camera.controls {
                println!("  {:<24} {}", c.id, c.value);
            }
        }
        return Ok(0);
    }
    let action = match pos.as_slice() {
        ["reset"] => CameraAction::Reset,
        ["set", control, value] => {
            let v: i32 = value
                .parse()
                .map_err(|_| anyhow!("control value must be an integer, not `{value}`"))?;
            CameraAction::Set {
                control: (*control).to_string(),
                value: v,
            }
        }
        [preset] => CameraAction::Preset((*preset).to_string()),
        _ => {
            return Err(anyhow!(
                "usage: coupler camera [PRESET|reset|set CONTROL VALUE] [--json]"
            ));
        }
    };
    let r = send_ensured(&Request::Camera { action })?;
    println!("{}", r.message.unwrap_or_else(|| "updated".into()));
    Ok(0)
}

fn scene_cmd(args: &[String]) -> Result<i32> {
    let json = flag(args, "--json");
    let pos = words(args, &[]);
    if pos.is_empty() || matches!(pos.as_slice(), ["ls" | "list"]) {
        let s = snapshot()?;
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "active": s.active_scene,
                    "scenes": s.scenes,
                    "last_results": s.scene_results,
                }))?
            );
        } else if s.scenes.is_empty() {
            println!("No scenes configured.");
        } else {
            for sc in &s.scenes {
                let mark = if s.active_scene.as_deref() == Some(sc.name.as_str()) {
                    "*"
                } else {
                    " "
                };
                println!("{mark} {:<12} {}", sc.name, sc.summary);
            }
        }
        return Ok(0);
    }
    let [name] = pos.as_slice() else {
        return Err(anyhow!("usage: coupler scene [NAME|ls] [--json]"));
    };
    let r = send_ensured(&Request::Scene {
        name: (*name).to_string(),
    })?;
    println!("{}", r.message.unwrap_or_else(|| format!("scene {name}")));
    Ok(0)
}

fn open(toggle: bool, args: &[String]) -> Result<i32> {
    let (cfg, _) = Config::load();
    // Ask the compositor first: the cursor is still on the lamp.
    let anchor = anchor(&cfg.bar.namespace, flag(args, "--center"));
    let tab = option(args, "--tab")?.map(String::from);
    let session = Session::current();
    let req = if toggle {
        Request::Toggle {
            anchor,
            session,
            tab,
        }
    } else {
        Request::Show {
            anchor,
            session,
            tab,
        }
    };
    send_ensured(&req)?;
    Ok(0)
}

/// Runs the new `coupler bar` in this process after an upgrade replaced
/// the binary.
fn reexec_bar(args: &[String]) {
    use std::os::unix::process::CommandExt;
    if let Some(exe) = paths::exe() {
        let err = std::process::Command::new(exe).arg("bar").args(args).exec();
        eprintln!("coupler: cannot restart the bar module: {err}");
    }
}

/// Which lamp `coupler bar` prints.
fn lamp(args: &[String]) -> Result<Lamp> {
    if args.iter().any(|a| a == "--drives") {
        return Ok(Lamp::Drives);
    }
    let Some(i) = args.iter().position(|a| a == "--lights") else {
        return Ok(Lamp::Devices);
    };
    Ok(match args.get(i + 1).map(String::as_str) {
        None => Lamp::Lights,
        Some("on") => Lamp::LightsOn,
        Some("off") => Lamp::LightsOff,
        Some(other) => return Err(anyhow!("--lights takes on or off, not `{other}`")),
    })
}

/// A waybar module: a JSON line per change, straight from the daemon.
fn bar(args: &[String]) -> Result<i32> {
    let lamp = lamp(args)?;
    let offline = serde_json::to_string(&coupler_core::bar::offline(lamp))?;
    let mut out = std::io::stdout().lock();
    let mut last = String::new();
    let mut started: Option<std::time::Instant> = None;
    loop {
        if paths::exe_replaced() {
            reexec_bar(args);
        }
        match coupler_core::protocol::subscribe_raw(SubKind::Bar, Some(lamp)) {
            Ok(lines) => {
                for line in lines {
                    let Ok(line) = line else { break };
                    if line != last {
                        writeln!(out, "{line}")?;
                        out.flush()?;
                        last = line;
                    }
                }
            }
            Err(_) if started.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) => {
                started = Some(std::time::Instant::now());
                let _ = ensure_daemon();
                continue;
            }
            Err(_) => {}
        }
        if last != offline {
            writeln!(out, "{offline}")?;
            out.flush()?;
            last = offline.clone();
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn phones_cmd(args: &[String]) -> Result<i32> {
    let s = if flag(args, "--refresh") {
        send_ensured(&Request::PhoneRefresh)?
            .snapshot
            .map(|s| *s)
            .unwrap_or_default()
    } else {
        snapshot()?
    };
    let mut out = std::io::stdout().lock();
    if flag(args, "--json") {
        writeln!(out, "{}", serde_json::to_string_pretty(&s.phones)?)?;
        return Ok(0);
    }
    if let Some(m) = &s.phones.adb_mismatch {
        writeln!(
            out,
            "warning: port 5037 owned by {}, expected {} (run `coupler phone restart-adb`)",
            m.running, m.expected
        )?;
    }
    if let Some(err) = &s.phones.error {
        writeln!(out, "error: {err}")?;
    }
    if s.phones.phones.is_empty() {
        writeln!(out, "No Android phones.")?;
        return Ok(0);
    }
    for p in &s.phones.phones {
        let batt = match (p.battery_percent, p.charging) {
            (Some(b), Some(true)) => format!("{b}%+"),
            (Some(b), _) => format!("{b}%"),
            (None, _) => "-".into(),
        };
        let screen = p.screen.map(|sc| sc.label()).unwrap_or("-");
        let mut extra = Vec::new();
        if let Some(l) = &p.locked_by {
            extra.push(format!("held:{}", l.holder));
        }
        if let Some(a) = &p.action_needed {
            extra.push(a.clone());
        }
        let suffix = if extra.is_empty() {
            String::new()
        } else {
            format!("  {}", extra.join(" | "))
        };
        writeln!(
            out,
            "{:<18} {:<12} {:<8} {:<5} {:<9} {}{}",
            p.name,
            p.state.as_str(),
            p.transport.label(),
            batt,
            screen,
            p.serial,
            suffix
        )?;
    }
    Ok(0)
}

fn phone_cmd(args: &[String]) -> Result<i32> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(anyhow!(
            "usage: coupler phone <mirror|claim|release|run|restart-adb> ..."
        ));
    };
    let rest = &args[1..];
    match sub {
        "mirror" => {
            let pos = words(rest, &[]);
            let target = pos.first().map(|s| s.to_string());
            let r = send_ensured(&Request::PhoneMirror {
                target,
                session: Session::current(),
            })?;
            println!("{}", r.message.unwrap_or_else(|| "mirroring".into()));
            Ok(0)
        }
        "restart-adb" => {
            let r = send_ensured(&Request::PhoneRestartAdb)?;
            println!("{}", r.message.unwrap_or_else(|| "adb restarted".into()));
            Ok(0)
        }
        "claim" => {
            let pos = words(rest, &["--holder", "--pid", "--ttl"]);
            let Some(target) = pos.first().copied() else {
                return Err(anyhow!(
                    "usage: coupler phone claim PHONE --holder NAME [--pid PID] [--ttl SPAN] [--json]"
                ));
            };
            let Some(holder) = option(rest, "--holder")?.map(String::from) else {
                return Err(anyhow!(
                    "usage: coupler phone claim PHONE --holder NAME [--pid PID] [--ttl SPAN] [--json]"
                ));
            };
            let pid = match option(rest, "--pid")? {
                Some(v) => Some(
                    v.parse::<u32>()
                        .map_err(|_| anyhow!("--pid takes a process id, not `{v}`"))?,
                ),
                None => None,
            };
            let ttl_secs = match option(rest, "--ttl")? {
                Some(v) => {
                    let ms = coupler_core::time::parse_span(v)
                        .ok_or_else(|| anyhow!("`{v}` is not a span such as 30s, 5m or 1h"))?;
                    Some((ms / 1000).max(1))
                }
                None => None,
            };
            let r = send_ensured(&Request::PhoneClaim {
                target: target.into(),
                holder,
                pid,
                ttl_secs,
            })?;
            if flag(rest, "--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&r.phone.unwrap_or_default())?
                );
            } else {
                println!("{}", r.message.unwrap_or_else(|| "claimed".into()));
            }
            Ok(0)
        }
        "release" => {
            let pos = words(rest, &["--holder"]);
            let Some(target) = pos.first().copied() else {
                return Err(anyhow!(
                    "usage: coupler phone release PHONE [--holder NAME] [--force]"
                ));
            };
            let holder = option(rest, "--holder")?.map(String::from);
            let force = flag(rest, "--force");
            let r = send_ensured(&Request::PhoneRelease {
                target: target.into(),
                holder,
                token: None,
                force,
            })?;
            println!("{}", r.message.unwrap_or_else(|| "released".into()));
            Ok(0)
        }
        "run" => phone_run(rest),
        other => Err(anyhow!(
            "unknown phone command `{other}` (expected mirror, claim, release, run or restart-adb)"
        )),
    }
}

struct LeaseGuard {
    target: String,
    holder: String,
    token: Option<u64>,
    active: bool,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = coupler_core::protocol::request(&Request::PhoneRelease {
                target: self.target.clone(),
                holder: Some(self.holder.clone()),
                token: self.token,
                force: false,
            });
        }
    }
}

static RUN_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn on_run_signal(sig: libc::c_int, info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    // Kernel-generated SIGINT from the tty already reached the child's
    // foreground process group; avoid sending a second SIGINT.
    if sig == libc::SIGINT && !info.is_null() && unsafe { (*info).si_code } == libc::SI_KERNEL {
        return;
    }
    RUN_SIGNAL.store(sig, std::sync::atomic::Ordering::SeqCst);
}

struct SignalRestore {
    prev_int: libc::sigaction,
    prev_term: libc::sigaction,
}

impl SignalRestore {
    fn install() -> Self {
        RUN_SIGNAL.store(0, std::sync::atomic::Ordering::SeqCst);
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_run_signal as *const () as usize;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_SIGINFO;
            let mut prev_int: libc::sigaction = std::mem::zeroed();
            let mut prev_term: libc::sigaction = std::mem::zeroed();
            libc::sigaction(libc::SIGINT, &sa, &mut prev_int);
            libc::sigaction(libc::SIGTERM, &sa, &mut prev_term);
            Self {
                prev_int,
                prev_term,
            }
        }
    }
}

impl Drop for SignalRestore {
    fn drop(&mut self) {
        unsafe {
            libc::sigaction(libc::SIGINT, &self.prev_int, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &self.prev_term, std::ptr::null_mut());
        }
    }
}

fn prepend_path(dir: &std::path::Path) -> std::ffi::OsString {
    let mut dirs = vec![dir.to_path_buf()];
    if let Some(cur) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&cur));
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| dir.as_os_str().to_os_string())
}

fn phone_run(args: &[String]) -> Result<i32> {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let Some(sep) = args.iter().position(|a| a == "--") else {
        return Err(anyhow!(
            "usage: coupler phone run PHONE [--holder NAME] [--ttl SPAN] -- CMD [ARGS...]"
        ));
    };
    let head = &args[..sep];
    let cmd_args = &args[sep + 1..];
    let Some((prog, prog_args)) = cmd_args.split_first() else {
        return Err(anyhow!("missing command after `--`"));
    };
    let pos = words(head, &["--holder", "--ttl"]);
    let Some(target) = pos.first().copied() else {
        return Err(anyhow!(
            "usage: coupler phone run PHONE [--holder NAME] [--ttl SPAN] -- CMD [ARGS...]"
        ));
    };
    let holder = option(head, "--holder")?
        .map(String::from)
        .unwrap_or_else(|| format!("run:{}", std::process::id()));
    let ttl_secs = match option(head, "--ttl")? {
        Some(v) => {
            let ms = coupler_core::time::parse_span(v)
                .ok_or_else(|| anyhow!("`{v}` is not a span such as 30s, 5m or 1h"))?;
            Some((ms / 1000).max(1))
        }
        None => None,
    };
    let snap = snapshot()?;
    let adb_env = snap.phones.server_exe.or(snap.phones.adb_path);
    let r = send_ensured(&Request::PhoneClaim {
        target: target.into(),
        holder: holder.clone(),
        pid: Some(std::process::id()),
        ttl_secs,
    })?;
    let lease_created = r.lease_created;
    let phone = r
        .phone
        .ok_or_else(|| anyhow!("daemon did not return phone"))?;
    let token = phone.locked_by.as_ref().map(|l| l.token);
    let guard = LeaseGuard {
        target: phone.id.clone(),
        holder,
        token,
        active: lease_created,
    };
    if !phone.reachable {
        let hint = phone
            .action_needed
            .as_deref()
            .unwrap_or("phone is not ready");
        return Err(anyhow!(
            "{} is {} ({hint})",
            phone.name,
            phone.state.as_str()
        ));
    }
    let mut cmd = std::process::Command::new(prog);
    cmd.args(prog_args).env("ANDROID_SERIAL", &phone.serial);
    if let Some(adb) = adb_env {
        let adb_path = std::path::Path::new(&adb);
        if let Some(parent) = adb_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            cmd.env("PATH", prepend_path(parent));
        }
        cmd.env("ADB", adb);
    }
    let parent_pid = unsafe { libc::getpid() };
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent_pid {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
                libc::_exit(128 + libc::SIGTERM);
            }
            Ok(())
        });
    }
    let _sig_restore = SignalRestore::install();
    let mut child = cmd.spawn()?;
    let status = loop {
        let sig = RUN_SIGNAL.swap(0, std::sync::atomic::Ordering::SeqCst);
        if sig != 0 {
            unsafe {
                libc::kill(child.id() as libc::pid_t, sig);
            }
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    drop(guard);
    Ok(status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn options() {
        let a = s(&["--since", "2h", "--json", "--limit=5"]);
        assert_eq!(option(&a, "--since").unwrap(), Some("2h"));
        assert_eq!(option(&a, "--limit").unwrap(), Some("5"));
        assert!(flag(&a, "--json"));
        assert!(option(&s(&["--since"]), "--since").is_err());
        assert_eq!(
            words(&s(&["mx", "--json", "master"]), &[]),
            vec!["mx", "master"]
        );
        assert_eq!(lamp(&s(&[])).unwrap(), Lamp::Devices);
        assert_eq!(lamp(&s(&["--lights"])).unwrap(), Lamp::Lights);
        assert_eq!(lamp(&s(&["--lights", "on"])).unwrap(), Lamp::LightsOn);
        assert_eq!(lamp(&s(&["--drives"])).unwrap(), Lamp::Drives);
        assert!(lamp(&s(&["--lights", "dim"])).is_err());
    }

    #[test]
    fn headset_words() {
        let ask = |v: &[&str]| headset_ask(&s(v));
        assert_eq!(ask(&[]).unwrap(), HeadsetAsk::Both);
        assert_eq!(ask(&["sidetone"]).unwrap(), HeadsetAsk::Sidetone);
        assert_eq!(ask(&["eq", "get"]).unwrap(), HeadsetAsk::Eq);
        assert_eq!(
            ask(&["sidetone", "128"]).unwrap(),
            HeadsetAsk::Set(HeadsetAction::Sidetone(128))
        );
        assert_eq!(
            ask(&["eq", "focus"]).unwrap(),
            HeadsetAsk::Set(HeadsetAction::Eq(2))
        );
        assert!(ask(&["sidetone", "129"]).is_err());
        assert!(ask(&["eq", "4"]).is_err());
        assert!(ask(&["volume", "3"]).is_err());
        assert!(ask(&["eq", "1", "2"]).is_err());
    }

    #[test]
    fn picks_devices_by_name() {
        let d = |id: &str, name: &str| Device {
            id: id.into(),
            name: name.into(),
            address: Some("AA".into()),
            ..Default::default()
        };
        let list = vec![
            d("bt:1", "MX Master 3S"),
            d("bt:2", "Razer Leviathan"),
            d("bt:3", "MX Keys"),
        ];
        assert_eq!(pick(&list, "leviathan").unwrap().id, "bt:2");
        assert_eq!(pick(&list, "bt:3").unwrap().id, "bt:3");
        assert!(
            pick(&list, "mx")
                .unwrap_err()
                .to_string()
                .contains("MX Master 3S, MX Keys")
        );
        assert!(pick(&list, "nothing").is_err());
    }

    /// Every command and flag is in the man page and the completions.
    #[test]
    fn documented() {
        let man = include_str!("../../../packaging/man/coupler.1");
        let bash = include_str!("../../../packaging/completions/coupler.bash");
        let zsh = include_str!("../../../packaging/completions/_coupler");
        let fish = include_str!("../../../packaging/completions/coupler.fish");
        for word in [
            "devices",
            "volumes",
            "drives",
            "drive",
            "phones",
            "phone",
            "mirror",
            "claim",
            "release",
            "restart-adb",
            "watch",
            "light",
            "headset",
            "sidetone",
            "eq",
            "mat",
            "camera",
            "scene",
            "open",
            "connect",
            "disconnect",
            "forget",
            "trust",
            "log",
            "status",
            "toggle",
            "show",
            "hide",
            "bar",
            "daemon",
            "restart",
            "--kind",
            "--json",
            "--since",
            "--limit",
            "--center",
            "--tab",
            "--view",
            "--refresh",
            "--holder",
            "--ttl",
            "--lights",
            "--drives",
            "deck",
        ] {
            assert!(HELP.contains(word), "help lacks {word}");
            for (name, text) in [("man", man), ("bash", bash), ("zsh", zsh), ("fish", fish)] {
                let w = word.trim_start_matches('-');
                assert!(text.contains(w), "{name} lacks {word}");
            }
        }
    }
}
