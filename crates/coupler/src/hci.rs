//! Hardware diagnostics for the local Bluetooth adapter:
//! - Unprivileged HCI link-role lookup (`HCIGETCONNLIST` on `AF_BLUETOOTH`)
//!   so Coupler sees `CENTRAL` vs `PERIPHERAL` without spawning `sudo hcitool`.
//! - Read-only sysfs inspection for the TP-Link UB500 (`2357:0604`), disabled
//!   onboard MediaTek (`13d3:3602`), and `btusb` autosuspend parameter.
//! - Allowlisted systemd unit start via D-Bus (`org.freedesktop.systemd1`) for
//!   `bt-dongle-watchdog.service` and `bt-force-central.service` (guarded by
//!   `packaging/polkit/50-coupler.rules`).

use anyhow::{Result, anyhow};
use coupler_core::model::{AdapterHealth, AdapterState, LinkRole, LinkTransport};
use std::collections::HashMap;
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

/// TP-Link UB500 USB adapter (Realtek RTL8761B).
pub const UB500_VID: &str = "2357";
pub const UB500_PID: &str = "0604";
/// Onboard MediaTek MT7925 Bluetooth USB function (deauthorized by dot-files).
pub const MEDIATEK_VID: &str = "13d3";
pub const MEDIATEK_PID: &str = "3602";

/// Systemd units Coupler is permitted to start via polkit.
pub const WATCHDOG_UNIT: &str = "bt-dongle-watchdog.service";
pub const FORCE_CENTRAL_UNIT: &str = "bt-force-central.service";

const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_HCI: libc::c_int = 1;
/// `_IOR('H', 212, int)` on Linux.
const HCIGETCONNLIST: libc::c_ulong = 0x8004_48d4;
const MAX_CONNS: usize = 32;
/// `HCI_LM_MASTER` (kernel `net/bluetooth/hci.h`).
const HCI_LM_MASTER: u32 = 0x0001;
/// `ACL_LINK` and `LE_LINK` (kernel `net/bluetooth/hci.h`).
const ACL_LINK: u8 = 0x01;
const LE_LINK: u8 = 0x80;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HciConnInfo {
    handle: u16,
    bdaddr: [u8; 6],
    link_type: u8,
    out: u8,
    state: u16,
    link_mode: u32,
}

#[repr(C)]
struct HciConnListReq {
    dev_id: u16,
    conn_num: u16,
    conn_info: [HciConnInfo; MAX_CONNS],
}

/// Parses `N` from `/org/bluez/hciN` (defaults to `0`).
pub fn parse_hci_id(adapter_path: Option<&str>) -> u16 {
    let Some(path) = adapter_path else {
        return 0;
    };
    path.rsplit('/')
        .next()
        .and_then(|s| s.strip_prefix("hci"))
        .and_then(|n| n.parse::<u16>().ok())
        .unwrap_or(0)
}

fn decode_conn_info(c: &HciConnInfo) -> (String, LinkTransport, LinkRole) {
    let b = c.bdaddr;
    let mac = format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        b[5], b[4], b[3], b[2], b[1], b[0]
    );
    let transport = match c.link_type {
        ACL_LINK => LinkTransport::Classic,
        LE_LINK => LinkTransport::Le,
        _ => LinkTransport::Unknown,
    };
    let role = if (c.link_mode & HCI_LM_MASTER) != 0 {
        LinkRole::Central
    } else {
        LinkRole::Peripheral
    };
    (mac, transport, role)
}

fn collect_links(entries: &[HciConnInfo]) -> HashMap<String, (LinkTransport, LinkRole)> {
    let mut out = HashMap::new();
    for info in entries {
        // Skip SCO/eSCO and other non-ACL/LE links so voice channels sharing a
        // headset MAC cannot mask a Classic ACL PERIPHERAL link.
        if info.link_type != ACL_LINK && info.link_type != LE_LINK {
            continue;
        }
        let (mac, transport, role) = decode_conn_info(info);
        match out.get(&mac) {
            // Prefer Classic ACL over LE when a dual-mode device has both.
            Some((LinkTransport::Classic, _)) if transport == LinkTransport::Le => {}
            _ => {
                out.insert(mac, (transport, role));
            }
        }
    }
    out
}

/// Queries live HCI links for `adapter_path` without elevated privileges.
/// Returns an empty map on unsupported kernels, permission errors, or no adapter.
pub fn read_links(adapter_path: Option<&str>) -> HashMap<String, (LinkTransport, LinkRole)> {
    let dev_id = parse_hci_id(adapter_path);
    // SAFETY: standard Linux socket call with constant domain/type/protocol.
    let raw_fd = unsafe {
        libc::socket(
            AF_BLUETOOTH,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            BTPROTO_HCI,
        )
    };
    if raw_fd < 0 {
        return HashMap::new();
    }
    // SAFETY: raw_fd is a newly owned valid file descriptor checked >= 0 above.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mut req = HciConnListReq {
        dev_id,
        conn_num: MAX_CONNS as u16,
        conn_info: [HciConnInfo::default(); MAX_CONNS],
    };
    // SAFETY: `req` is `#[repr(C)]` matching `struct hci_conn_list_req` with `MAX_CONNS` trailing slots.
    let rc = unsafe { libc::ioctl(fd.as_raw_fd(), HCIGETCONNLIST as _, &mut req as *mut _) };
    if rc < 0 {
        return HashMap::new();
    }
    let count = usize::from(req.conn_num).min(MAX_CONNS);
    collect_links(&req.conn_info[..count])
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn usb_vid_pid(dir: &Path) -> Option<(String, String)> {
    let vid = read_trimmed(&dir.join("idVendor"))?.to_ascii_lowercase();
    let pid = read_trimmed(&dir.join("idProduct"))?.to_ascii_lowercase();
    Some((vid, pid))
}

fn find_usb_device(want_vid: &str, want_pid: &str) -> Option<(PathBuf, Option<bool>)> {
    let entries = fs::read_dir("/sys/bus/usb/devices").ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        let Some((vid, pid)) = usb_vid_pid(&p) else {
            continue;
        };
        if vid == want_vid && pid == want_pid {
            let auth = read_trimmed(&p.join("authorized")).map(|v| v != "0");
            return Some((p, auth));
        }
    }
    None
}

fn adapter_usb_vid_pid(hci: &str) -> Option<(String, String)> {
    let dev_link = Path::new("/sys/class/bluetooth").join(hci).join("device");
    let mut cur = fs::canonicalize(dev_link).ok()?;
    for _ in 0..4 {
        if let Some(pair) = usb_vid_pid(&cur) {
            return Some(pair);
        }
        cur = cur.parent()?.to_path_buf();
    }
    None
}

fn btusb_autosuspend_off() -> Option<bool> {
    let val = read_trimmed(Path::new("/sys/module/btusb/parameters/enable_autosuspend"))?;
    Some(val.eq_ignore_ascii_case("n") || val == "0")
}

#[derive(Debug, Clone, Default)]
struct UsbFacts {
    hci: Option<String>,
    powered: Option<bool>,
    bluez_running: bool,
    adapter_vid_pid: Option<(String, String)>,
    ub500_present: bool,
    onboard_disabled: Option<bool>,
    autosuspend_off: Option<bool>,
}

fn classify_adapter(f: UsbFacts) -> AdapterHealth {
    let base = AdapterHealth {
        hci: f.hci.clone(),
        onboard_disabled: f.onboard_disabled,
        autosuspend_off: f.autosuspend_off,
        ..Default::default()
    };
    let vid_pid = f
        .adapter_vid_pid
        .as_ref()
        .map(|(v, p)| (v.as_str(), p.as_str()));
    match (f.hci.as_deref(), f.powered) {
        (Some(name), Some(false)) => AdapterHealth {
            state: AdapterState::Off,
            label: match vid_pid {
                Some((UB500_VID, UB500_PID)) => "UB500".into(),
                Some((MEDIATEK_VID, MEDIATEK_PID)) => "MediaTek".into(),
                _ => name.to_string(),
            },
            detail: Some("Bluetooth adapter is powered off.".into()),
            ..base
        },
        (Some(name), _) => match vid_pid {
            Some((MEDIATEK_VID, MEDIATEK_PID)) if f.ub500_present => AdapterHealth {
                state: AdapterState::OnboardConflict,
                label: "MediaTek (onboard)".into(),
                detail: Some(
                    "Onboard MediaTek controller is active instead of the UB500 dongle.".into(),
                ),
                ..base
            },
            Some((MEDIATEK_VID, MEDIATEK_PID)) => AdapterHealth {
                state: AdapterState::Healthy,
                label: "MediaTek".into(),
                ..base
            },
            Some((UB500_VID, UB500_PID)) => AdapterHealth {
                state: AdapterState::Healthy,
                label: "UB500".into(),
                ..base
            },
            _ => AdapterHealth {
                state: AdapterState::Healthy,
                label: name.to_string(),
                ..base
            },
        },
        (None, _) if !f.bluez_running => AdapterHealth {
            state: AdapterState::Missing,
            hci: None,
            label: "Bluetooth".into(),
            detail: Some("BlueZ is not running.".into()),
            ..base
        },
        (None, _) if f.ub500_present => AdapterHealth {
            state: AdapterState::FirmwareStuck,
            hci: None,
            label: "UB500".into(),
            detail: Some(
                "USB 2357:0604 detected, but BlueZ reports no controller (RTL8761B firmware timeout)."
                    .into(),
            ),
            can_reset_ub500: true,
            ..base
        },
        (None, _) => AdapterHealth {
            state: AdapterState::Missing,
            hci: None,
            label: "Bluetooth".into(),
            detail: Some("No Bluetooth controller found.".into()),
            ..base
        },
    }
}

/// Tracks continuous firmware-stuck time so brief BlueZ restarts, login gaps,
/// or dongle replugs do not trigger false alarms. Returns `(confirmed, recheck_in)`.
/// Every unconfirmed stuck reading asks for a recheck after the remaining grace
/// time so an early timer from a prior cycle can never drop the confirmation.
pub fn confirm_firmware_stuck(
    raw_stuck: bool,
    since: &mut Option<std::time::Instant>,
    now: std::time::Instant,
    grace: std::time::Duration,
) -> (bool, Option<std::time::Duration>) {
    if !raw_stuck {
        *since = None;
        return (false, None);
    }
    match *since {
        None => {
            *since = Some(now);
            (false, Some(grace))
        }
        Some(start) => {
            let elapsed = now.saturating_duration_since(start);
            if elapsed >= grace {
                (true, None)
            } else {
                (false, Some(grace.saturating_sub(elapsed)))
            }
        }
    }
}

/// Probes BlueZ adapter presence and USB sysfs state for UB500 / MediaTek.
pub fn probe_adapter(
    adapter_path: Option<&str>,
    powered: Option<bool>,
    bluez_running: bool,
) -> AdapterHealth {
    let hci = adapter_path
        .and_then(|p| p.rsplit('/').next())
        .filter(|s| s.starts_with("hci"))
        .map(String::from);
    let adapter_vid_pid = hci.as_deref().and_then(adapter_usb_vid_pid);
    let ub500_present = find_usb_device(UB500_VID, UB500_PID).is_some();
    let onboard_disabled =
        find_usb_device(MEDIATEK_VID, MEDIATEK_PID).and_then(|(_, auth)| auth.map(|a| !a));
    let autosuspend_off = btusb_autosuspend_off();
    let mut health = classify_adapter(UsbFacts {
        hci,
        powered,
        bluez_running,
        adapter_vid_pid,
        ub500_present,
        onboard_disabled,
        autosuspend_off,
    });
    // Both units are the user's own; without them the buttons could only
    // fail.
    health.can_reset_ub500 &= unit_installed(WATCHDOG_UNIT);
    health.can_force_central = unit_installed(FORCE_CENTRAL_UNIT);
    health
}

/// Whether a system unit is on disk.
fn unit_installed(unit: &str) -> bool {
    [
        "/etc/systemd/system",
        "/run/systemd/system",
        "/usr/local/lib/systemd/system",
        "/usr/lib/systemd/system",
    ]
    .iter()
    .any(|dir| std::path::Path::new(dir).join(unit).exists())
}

/// Starts one of Coupler's allowlisted systemd system units through polkit.
pub fn start_unit(unit: &str) -> Result<()> {
    if unit != WATCHDOG_UNIT && unit != FORCE_CENTRAL_UNIT {
        return Err(anyhow!("refusing to start unknown unit {unit}"));
    }
    let conn = crate::dbus::system(std::time::Duration::from_secs(15))?;
    let res = zbus::block_on(conn.call_method(
        Some("org.freedesktop.systemd1"),
        "/org/freedesktop/systemd1",
        Some("org.freedesktop.systemd1.Manager"),
        "StartUnit",
        &(unit, "replace"),
    ));
    match res {
        Ok(_) => Ok(()),
        Err(e) => {
            let msg = format!("{e:#}");
            if msg.contains("AccessDenied")
                || msg.contains("InteractiveAuthorizationRequired")
                || msg.contains("NotAuthorized")
            {
                Err(anyhow!(
                    "not authorized to start {unit}; install 50-coupler.rules or run: sudo systemctl start {unit}"
                ))
            } else {
                Err(anyhow!("cannot start {unit}: {msg}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hci_index() {
        assert_eq!(parse_hci_id(Some("/org/bluez/hci0")), 0);
        assert_eq!(parse_hci_id(Some("/org/bluez/hci2")), 2);
        assert_eq!(parse_hci_id(None), 0);
    }

    #[test]
    fn decodes_hci_conn_info_roles_and_order() {
        let le = HciConnInfo {
            handle: 16,
            bdaddr: [0x18, 0x9A, 0x74, 0x2C, 0x53, 0xDF],
            link_type: LE_LINK,
            out: 1,
            state: 1,
            link_mode: 0x07,
        };
        let (mac, t, r) = decode_conn_info(&le);
        assert_eq!(mac, "DF:53:2C:74:9A:18");
        assert_eq!(t, LinkTransport::Le);
        assert_eq!(r, LinkRole::Central);

        let acl = HciConnInfo {
            handle: 2,
            bdaddr: [0xCB, 0x60, 0x3D, 0x4B, 0x9A, 0x28],
            link_type: ACL_LINK,
            out: 0,
            state: 1,
            link_mode: 0x00,
        };
        let (mac, t, r) = decode_conn_info(&acl);
        assert_eq!(mac, "28:9A:4B:3D:60:CB");
        assert_eq!(t, LinkTransport::Classic);
        assert_eq!(r, LinkRole::Peripheral);
    }

    #[test]
    fn collect_links_skips_sco_and_prefers_classic() {
        let mac = [0xCB, 0x60, 0x3D, 0x4B, 0x9A, 0x28];
        let acl = HciConnInfo {
            handle: 2,
            bdaddr: mac,
            link_type: ACL_LINK,
            out: 0,
            state: 1,
            link_mode: 0x00,
        };
        let sco = HciConnInfo {
            handle: 3,
            bdaddr: mac,
            link_type: 0x00,
            out: 0,
            state: 1,
            link_mode: HCI_LM_MASTER,
        };
        let esco = HciConnInfo {
            handle: 4,
            bdaddr: mac,
            link_type: 0x02,
            out: 0,
            state: 1,
            link_mode: HCI_LM_MASTER,
        };
        let le = HciConnInfo {
            handle: 5,
            bdaddr: mac,
            link_type: LE_LINK,
            out: 1,
            state: 1,
            link_mode: HCI_LM_MASTER,
        };
        let map = collect_links(&[acl, sco, esco, le]);
        assert_eq!(
            map.get("28:9A:4B:3D:60:CB"),
            Some(&(LinkTransport::Classic, LinkRole::Peripheral))
        );
    }

    #[test]
    fn classifies_frostyarch_and_generic_adapters() {
        let bluez_down = classify_adapter(UsbFacts {
            bluez_running: false,
            ub500_present: true,
            ..Default::default()
        });
        assert_eq!(bluez_down.state, AdapterState::Missing);
        assert!(!bluez_down.can_reset_ub500);

        let stuck = classify_adapter(UsbFacts {
            bluez_running: true,
            ub500_present: true,
            onboard_disabled: Some(true),
            autosuspend_off: Some(true),
            ..Default::default()
        });
        assert_eq!(stuck.state, AdapterState::FirmwareStuck);
        assert!(stuck.can_reset_ub500);

        let conflict = classify_adapter(UsbFacts {
            hci: Some("hci0".into()),
            powered: Some(true),
            bluez_running: true,
            ub500_present: true,
            adapter_vid_pid: Some((MEDIATEK_VID.into(), MEDIATEK_PID.into())),
            ..Default::default()
        });
        assert_eq!(conflict.state, AdapterState::OnboardConflict);

        let mediatek_only = classify_adapter(UsbFacts {
            hci: Some("hci0".into()),
            powered: Some(true),
            bluez_running: true,
            ub500_present: false,
            adapter_vid_pid: Some((MEDIATEK_VID.into(), MEDIATEK_PID.into())),
            ..Default::default()
        });
        assert_eq!(mediatek_only.state, AdapterState::Healthy);
        assert_eq!(mediatek_only.label, "MediaTek");

        let ok = classify_adapter(UsbFacts {
            hci: Some("hci0".into()),
            powered: Some(true),
            bluez_running: true,
            ub500_present: true,
            adapter_vid_pid: Some((UB500_VID.into(), UB500_PID.into())),
            onboard_disabled: Some(true),
            autosuspend_off: Some(true),
        });
        assert_eq!(ok.state, AdapterState::Healthy);
        assert_eq!(ok.label, "UB500");

        let generic = classify_adapter(UsbFacts {
            hci: Some("hci1".into()),
            powered: Some(true),
            bluez_running: true,
            adapter_vid_pid: Some(("8087".into(), "0033".into())),
            ..Default::default()
        });
        assert_eq!(generic.state, AdapterState::Healthy);
        assert_eq!(generic.label, "hci1");
    }

    #[test]
    fn firmware_stuck_waits_for_grace_period() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let grace = Duration::from_secs(30);
        let mut since = None;
        assert_eq!(
            confirm_firmware_stuck(true, &mut since, t0, grace),
            (false, Some(grace))
        );
        assert_eq!(
            confirm_firmware_stuck(true, &mut since, t0 + Duration::from_secs(10), grace),
            (false, Some(Duration::from_secs(20)))
        );
        assert_eq!(
            confirm_firmware_stuck(true, &mut since, t0 + grace, grace),
            (true, None)
        );
        assert_eq!(
            confirm_firmware_stuck(false, &mut since, t0 + Duration::from_secs(35), grace),
            (false, None)
        );
        assert!(since.is_none());

        // Round 2 regression: stuck at 0s, BlueZ restarts at 10s, stuck again
        // at 12s. An older timer firing at 30.25s must still ask for a recheck.
        let mut since = None;
        assert_eq!(
            confirm_firmware_stuck(true, &mut since, t0, grace),
            (false, Some(grace))
        );
        assert_eq!(
            confirm_firmware_stuck(false, &mut since, t0 + Duration::from_secs(10), grace),
            (false, None)
        );
        assert_eq!(
            confirm_firmware_stuck(true, &mut since, t0 + Duration::from_secs(12), grace),
            (false, Some(grace))
        );
        let (confirmed, recheck) =
            confirm_firmware_stuck(true, &mut since, t0 + Duration::from_millis(30_250), grace);
        assert!(!confirmed);
        assert_eq!(recheck, Some(Duration::from_millis(11_750)));
        assert_eq!(
            confirm_firmware_stuck(true, &mut since, t0 + Duration::from_secs(42), grace),
            (true, None)
        );
    }

    #[test]
    fn rejects_arbitrary_systemd_units() {
        assert!(start_unit("sshd.service").is_err());
    }
}
