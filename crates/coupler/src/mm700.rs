//! Corsair MM700 RGB doorway mousepad lighting thread over hidraw.
//!
//! Speaks the Corsair V2 wired protocol (`0x08` command header, 65-byte hidraw
//! packets with leading `0x00` report id) on `input1`. Watches `/dev` with
//! inotify when unplugged, avoids spinning on `EACCES`, and sends a keepalive
//! frame every 30 seconds so the mat never reverts to its hardware rainbow.

use crate::daemon::{Shared, update};
use crate::notify::{self, Inotify};
use coupler_core::config::MatConfig;
use coupler_core::mm700::{
    self, LIGHT_CTRL_FALLBACK, LIGHT_CTRL_PRIMARY, MatAction, MatOverride, MatState, PACKET_SIZE,
    RENDER_MODE_SW, ZoneBrightness,
};
use std::collections::BTreeSet;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const SYS: &str = "/sys/class/hidraw";
const KEEPALIVE: Duration = Duration::from_secs(20);
const REPLY_WAIT: Duration = Duration::from_millis(250);

pub enum Cmd {
    Action(MatAction, mpsc::Sender<Result<String, String>>),
    Triggers(BTreeSet<String>),
    Config(Box<MatConfig>),
}

/// Finds an MM700 RGB `input1` hidraw node from sysfs.
pub fn find(sys: &Path) -> Option<(PathBuf, u16, &'static str)> {
    let mut entries: Vec<_> = std::fs::read_dir(sys).ok()?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    entries.into_iter().find_map(|e| {
        let uevent = std::fs::read_to_string(e.path().join("device/uevent")).ok()?;
        let (product, name) = mm700::matches_uevent(&uevent)?;
        Some((Path::new("/dev").join(e.file_name()), product, name))
    })
}

fn open_rw(node: &Path) -> io::Result<OwnedFd> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(node.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: valid C string path; fd is checked and owned.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn write_pkt(fd: &OwnedFd, pkt: &[u8; PACKET_SIZE]) -> io::Result<()> {
    // SAFETY: writing a fixed 65-byte Corsair V2 hidraw packet.
    let n = unsafe {
        libc::write(
            fd.as_raw_fd(),
            pkt.as_ptr() as *const libc::c_void,
            pkt.len(),
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_reply(fd: &OwnedFd, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = timeout.as_millis().min(2000) as i32;
    let n = unsafe { libc::poll(&mut pfd, 1, ms) };
    if n <= 0 {
        return Ok(None);
    }
    if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
        return Err(io::Error::from(io::ErrorKind::NotConnected));
    }
    let mut buf = [0u8; 128];
    let len = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    if len <= 0 {
        return Ok(None);
    }
    Ok(Some(buf[..len as usize].to_vec()))
}

fn xfer(fd: &OwnedFd, pkt: &[u8; PACKET_SIZE]) -> io::Result<Option<Vec<u8>>> {
    write_pkt(fd, pkt)?;
    read_reply(fd, REPLY_WAIT)
}

fn drain_replies(fd: &OwnedFd) {
    for _ in 0..8 {
        match read_reply(fd, Duration::ZERO) {
            Ok(Some(_)) => {}
            _ => break,
        }
    }
}

fn response_error_byte(resp: &[u8], expected_op: u8) -> u8 {
    if resp.len() >= 3 && resp[0] == 0x00 && resp[1] == expected_op {
        resp[2]
    } else if resp.len() >= 4 && resp[0] == 0x00 && resp[1] == 0x00 && resp[2] == expected_op {
        resp[3]
    } else if resp.len() >= 3 {
        resp[2]
    } else {
        0
    }
}

fn init_device(fd: &OwnedFd) -> io::Result<u8> {
    drain_replies(fd);
    let _ = xfer(fd, &mm700::pkt_stop_tx(0))?;
    if let Some(resp) = xfer(fd, &mm700::pkt_set_render_mode(RENDER_MODE_SW))? {
        let err = response_error_byte(&resp, mm700::OP_SET);
        if err > 0 {
            eprintln!("coupler: mm700 set software mode returned 0x{err:02x}");
        }
    }
    let mut light_ctrl = LIGHT_CTRL_FALLBACK;
    if let Some(resp) = xfer(fd, &mm700::pkt_start_tx(0, light_ctrl))? {
        let err = response_error_byte(&resp, mm700::OP_START_TX);
        if err > 0 {
            eprintln!(
                "coupler: mm700 activate ctrl 0x{light_ctrl:02x} returned 0x{err:02x}, trying 0x{LIGHT_CTRL_PRIMARY:02x}"
            );
            light_ctrl = LIGHT_CTRL_PRIMARY;
            if let Some(resp2) = xfer(fd, &mm700::pkt_start_tx(0, light_ctrl))? {
                let err2 = response_error_byte(&resp2, mm700::OP_START_TX);
                if err2 > 0 {
                    eprintln!(
                        "coupler: mm700 activate ctrl 0x{light_ctrl:02x} returned 0x{err2:02x}"
                    );
                }
            }
        }
    }
    Ok(light_ctrl)
}

fn send_frame(fd: &OwnedFd, zones: mm700::ZoneColors) -> io::Result<u8> {
    if let Some(resp) = xfer(fd, &mm700::pkt_frame(zones))? {
        let err = response_error_byte(&resp, mm700::OP_BLK_W1);
        if err > 0 {
            eprintln!(
                "coupler: mm700 frame write returned 0x{err:02x} (reply {:02x?})",
                &resp[..resp.len().min(8)]
            );
        }
        return Ok(err);
    }
    Ok(0)
}

fn send_keepalive(fd: &OwnedFd) -> io::Result<()> {
    if let Some(resp) = xfer(fd, &mm700::pkt_keepalive())? {
        let err = response_error_byte(&resp, mm700::OP_KEEPALIVE);
        if err > 0 {
            eprintln!("coupler: mm700 keepalive returned 0x{err:02x}");
        }
    }
    Ok(())
}

struct LiveMat {
    fd: OwnedFd,
    node: PathBuf,
    last_keepalive: Instant,
    last_sent: Option<mm700::ZoneColors>,
}

struct MatContext<'a> {
    cfg: &'a MatConfig,
    triggers: &'a BTreeSet<String>,
    ovr: MatOverride,
    brightness: u8,
    zone_brightness: ZoneBrightness,
    present: bool,
    name: &'a str,
    permission_error: Option<String>,
}

fn publish(d: &Shared, ctx: MatContext<'_>) -> mm700::ZoneColors {
    let (mode, zones, reason) = mm700::resolve(ctx.cfg, ctx.triggers, ctx.ovr);
    let state = MatState {
        present: ctx.present,
        name: ctx.name.to_string(),
        mode,
        reason,
        zones,
        brightness: ctx.brightness,
        zone_brightness: ctx.zone_brightness,
        override_mode: ctx.ovr,
        permission_error: ctx.permission_error,
    };
    update(d, |y| {
        y.set_mat(state);
    });
    zones.scaled_zones(ctx.brightness, ctx.zone_brightness)
}

pub fn run(d: Shared, rx: mpsc::Receiver<Cmd>) {
    let sys = Path::new(SYS);
    let ino = Inotify::new().ok();
    if let Some(i) = &ino {
        let _ = i.add(Path::new("/dev"), notify::CHANGES);
    }
    let mut cfg = d.lock().yard.config().mat.clone();
    let mut brightness = cfg.brightness;
    let mut zone_brightness = cfg.zone_brightness();
    let mut ovr = MatOverride::Auto;
    let mut triggers = BTreeSet::new();
    let mut live: Option<LiveMat> = None;
    let mut name = "Corsair MM700 RGB";
    let mut perm_error: Option<String> = None;
    let mut next_probe = Instant::now();
    let system_enabled =
        std::env::var_os("COUPLER_NO_SYSTEM").is_none_or(|v| v.is_empty() || v == "0");

    let mut scaled = publish(
        &d,
        MatContext {
            cfg: &cfg,
            triggers: &triggers,
            ovr,
            brightness,
            zone_brightness,
            present: false,
            name,
            permission_error: None,
        },
    );

    loop {
        if system_enabled && cfg.enabled && live.is_none() && Instant::now() >= next_probe {
            match find(sys) {
                Some((node, _, found_name)) => {
                    name = found_name;
                    match open_rw(&node) {
                        Ok(fd) => match init_device(&fd) {
                            Ok(light_ctrl) => {
                                eprintln!(
                                    "coupler: lighting {found_name} at {} (ctrl 0x{light_ctrl:02x})",
                                    node.display()
                                );
                                perm_error = None;
                                live = Some(LiveMat {
                                    fd,
                                    node,
                                    last_keepalive: Instant::now() - KEEPALIVE,
                                    last_sent: None,
                                });
                                scaled = publish(
                                    &d,
                                    MatContext {
                                        cfg: &cfg,
                                        triggers: &triggers,
                                        ovr,
                                        brightness,
                                        zone_brightness,
                                        present: true,
                                        name,
                                        permission_error: None,
                                    },
                                );
                            }
                            Err(e) => {
                                eprintln!("coupler: mm700 init {}: {e}", node.display());
                                next_probe = Instant::now() + Duration::from_secs(10);
                                scaled = publish(
                                    &d,
                                    MatContext {
                                        cfg: &cfg,
                                        triggers: &triggers,
                                        ovr,
                                        brightness,
                                        zone_brightness,
                                        present: false,
                                        name,
                                        permission_error: Some(format!("MM700 init failed: {e}")),
                                    },
                                );
                            }
                        },
                        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                            let msg = format!(
                                "no write permission on {} (install 62-coupler-mm700.rules)",
                                node.display()
                            );
                            if perm_error.as_deref() != Some(msg.as_str()) {
                                eprintln!("coupler: {msg}");
                                perm_error = Some(msg.clone());
                            }
                            next_probe = Instant::now() + Duration::from_secs(10);
                            scaled = publish(
                                &d,
                                MatContext {
                                    cfg: &cfg,
                                    triggers: &triggers,
                                    ovr,
                                    brightness,
                                    zone_brightness,
                                    present: false,
                                    name,
                                    permission_error: Some(msg),
                                },
                            );
                        }
                        Err(e) => {
                            eprintln!("coupler: {}: {e}", node.display());
                            next_probe = Instant::now() + Duration::from_secs(10);
                        }
                    }
                }
                None => {
                    perm_error = None;
                    next_probe = Instant::now() + Duration::from_secs(60);
                    scaled = publish(
                        &d,
                        MatContext {
                            cfg: &cfg,
                            triggers: &triggers,
                            ovr,
                            brightness,
                            zone_brightness,
                            present: false,
                            name,
                            permission_error: None,
                        },
                    );
                }
            }
        }

        if let Some(m) = live.as_mut() {
            let need_frame = m.last_sent != Some(scaled);
            let need_keepalive = m.last_keepalive.elapsed() >= KEEPALIVE;
            if need_frame || need_keepalive {
                let mut drop_live = false;
                if need_keepalive && let Err(e) = send_keepalive(&m.fd) {
                    eprintln!("coupler: mm700 {} disconnected: {e}", m.node.display());
                    drop_live = true;
                }
                if !drop_live {
                    let was_first = m.last_sent.is_none();
                    match send_frame(&m.fd, scaled) {
                        Ok(0) => {
                            if was_first {
                                eprintln!("coupler: mm700 applied initial color frame");
                            }
                            m.last_sent = Some(scaled);
                            m.last_keepalive = Instant::now();
                        }
                        Ok(_) => {
                            drop_live = true;
                        }
                        Err(e) => {
                            eprintln!("coupler: mm700 {} disconnected: {e}", m.node.display());
                            drop_live = true;
                        }
                    }
                }
                if drop_live {
                    live = None;
                    next_probe = Instant::now() + Duration::from_secs(2);
                    scaled = publish(
                        &d,
                        MatContext {
                            cfg: &cfg,
                            triggers: &triggers,
                            ovr,
                            brightness,
                            zone_brightness,
                            present: false,
                            name,
                            permission_error: None,
                        },
                    );
                }
            }
        }

        let wait = if !system_enabled || !cfg.enabled {
            Duration::from_secs(3600)
        } else if let Some(m) = &live {
            KEEPALIVE
                .saturating_sub(m.last_keepalive.elapsed())
                .max(Duration::from_millis(200))
        } else {
            next_probe
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(5))
        };

        // Check /dev hotplug non-blockingly when unplugged.
        if system_enabled
            && cfg.enabled
            && live.is_none()
            && let Some(i) = &ino
            && i.wait(Some(Duration::ZERO))
                .is_ok_and(|evs| !evs.is_empty())
        {
            next_probe = Instant::now();
        }

        match rx.recv_timeout(wait) {
            Ok(Cmd::Action(action, reply)) => {
                let msg = match action {
                    MatAction::Auto => {
                        ovr = MatOverride::Auto;
                        "mat auto".to_string()
                    }
                    MatAction::Off => {
                        ovr = MatOverride::Off;
                        "mat off".to_string()
                    }
                    MatAction::Color(rgb) => {
                        ovr = if rgb.is_off() {
                            MatOverride::Off
                        } else {
                            MatOverride::Solid(rgb)
                        };
                        format!("mat {}", rgb.hex())
                    }
                    MatAction::Brightness(b) => {
                        brightness = b.min(100);
                        format!("mat brightness {brightness}%")
                    }
                    MatAction::ZoneBrightness {
                        zone,
                        brightness: b,
                    } => {
                        zone_brightness.set(zone, b);
                        format!(
                            "mat {} {}% (L {}% \u{b7} R {}% \u{b7} logo {}%)",
                            zone.label(),
                            b.min(100),
                            zone_brightness.left,
                            zone_brightness.right,
                            zone_brightness.logo
                        )
                    }
                    MatAction::Balance(zb) => {
                        zone_brightness = ZoneBrightness {
                            left: zb.left.min(100),
                            right: zb.right.min(100),
                            logo: zb.logo.min(100),
                        };
                        format!(
                            "mat balance L {}% \u{b7} R {}% \u{b7} logo {}%",
                            zone_brightness.left, zone_brightness.right, zone_brightness.logo
                        )
                    }
                };
                scaled = publish(
                    &d,
                    MatContext {
                        cfg: &cfg,
                        triggers: &triggers,
                        ovr,
                        brightness,
                        zone_brightness,
                        present: live.is_some(),
                        name,
                        permission_error: perm_error.clone(),
                    },
                );
                let _ = reply.send(Ok(msg));
            }
            Ok(Cmd::Triggers(next)) => {
                if triggers != next {
                    triggers = next;
                    scaled = publish(
                        &d,
                        MatContext {
                            cfg: &cfg,
                            triggers: &triggers,
                            ovr,
                            brightness,
                            zone_brightness,
                            present: live.is_some(),
                            name,
                            permission_error: perm_error.clone(),
                        },
                    );
                }
            }
            Ok(Cmd::Config(next_cfg)) => {
                let was_enabled = cfg.enabled;
                cfg = *next_cfg;
                brightness = cfg.brightness;
                zone_brightness = cfg.zone_brightness();
                if !cfg.enabled {
                    live = None;
                } else if !was_enabled {
                    next_probe = Instant::now();
                }
                scaled = publish(
                    &d,
                    MatContext {
                        cfg: &cfg,
                        triggers: &triggers,
                        ovr,
                        brightness,
                        zone_brightness,
                        present: live.is_some(),
                        name,
                        permission_error: perm_error.clone(),
                    },
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unnumbered_and_numbered_status_bytes() {
        // 64-byte unnumbered hidraw error reply: [0x00, opcode, status, ...]
        let mut unnum_err = [0u8; 64];
        unnum_err[1] = mm700::OP_START_TX;
        unnum_err[2] = 0x05;
        assert_eq!(response_error_byte(&unnum_err, mm700::OP_START_TX), 0x05);

        // 64-byte unnumbered hidraw OK reply: [0x00, opcode, 0x00, ...]
        let mut unnum_ok = [0u8; 64];
        unnum_ok[1] = mm700::OP_START_TX;
        assert_eq!(response_error_byte(&unnum_ok, mm700::OP_START_TX), 0x00);

        // 65-byte numbered hidraw error reply: [0x00, 0x00, opcode, status, ...]
        let mut num_err = [0u8; 65];
        num_err[2] = mm700::OP_START_TX;
        num_err[3] = 0x05;
        assert_eq!(response_error_byte(&num_err, mm700::OP_START_TX), 0x05);
    }
}
