//! UDisks2 removable-drive daemon thread, auto-mount and lock-screen hold
//! policy, LUKS unlock (credential-broker or passphrase with cancellation and
//! broker timeout), `/proc` open-handle eject blocking with auto-clear watcher,
//! honest dirty-page flush progress, multi-partition sibling safety, and
//! Telegraph toast actions.

use crate::daemon::{Shared, update};
use crate::dbus;
use crate::lock_guard::LockState;
use coupler_core::config::{DrivesConfig, LockedPolicy};
use coupler_core::drives::{
    OpenHandle, SecretString, UdBlock, UdDrive, UnlockPrompt, Volume, VolumeOverlay, VolumeState,
    active_drive_siblings, build_volumes, clear_transitioned_overlays, format_bytes,
};
use coupler_core::now_ms;
use coupler_core::paths;
use std::collections::{HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const USAGE_REFRESH_MS: u64 = 30_000;
const AUTO_MOUNT_WAIT: Duration = Duration::from_secs(30);

enum BrokerErr {
    ExternalUnlock,
    Cancelled { already_unlocked: bool },
    TimedOut { already_unlocked: bool },
    Failed(String),
}

struct StartedFlag(std::path::PathBuf);

impl Drop for StartedFlag {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct ActiveUnlock {
    token: u64,
    cancel: Arc<AtomicBool>,
    child_pid: Arc<Mutex<Option<u32>>>,
}

struct Runtime {
    drives: HashMap<String, UdDrive>,
    blocks: HashMap<String, UdBlock>,
    overlays: HashMap<String, VolumeOverlay>,
    known_ids: HashSet<String>,
    held_ids: HashSet<String>,
    statvfs_checked_at: HashMap<(String, String), u64>,
    booted: bool,
    was_enabled: bool,
    notif_targets: HashMap<u32, String>,
    watcher_running: bool,
    lock_followed: bool,
    active_unlocks: HashMap<String, ActiveUnlock>,
    cancelled_unlocks: HashMap<String, Instant>,
    next_unlock_token: u64,
    next_bus_gen: u64,
    last_bus_gen: u64,
    next_gen: u64,
}

impl Runtime {
    fn new() -> Self {
        Runtime {
            drives: HashMap::new(),
            blocks: HashMap::new(),
            overlays: HashMap::new(),
            known_ids: HashSet::new(),
            held_ids: HashSet::new(),
            statvfs_checked_at: HashMap::new(),
            booted: false,
            was_enabled: true,
            notif_targets: HashMap::new(),
            watcher_running: false,
            lock_followed: false,
            active_unlocks: HashMap::new(),
            cancelled_unlocks: HashMap::new(),
            next_unlock_token: 0,
            next_bus_gen: 0,
            last_bus_gen: 0,
            next_gen: 0,
        }
    }
}

fn publish_lock() -> &'static Mutex<u64> {
    static PL: OnceLock<Mutex<u64>> = OnceLock::new();
    PL.get_or_init(|| Mutex::new(0))
}

fn rt() -> &'static Mutex<Runtime> {
    static RT: OnceLock<Mutex<Runtime>> = OnceLock::new();
    RT.get_or_init(|| Mutex::new(Runtime::new()))
}

fn busy_table() -> &'static (Mutex<HashSet<String>>, Condvar) {
    static BUSY: OnceLock<(Mutex<HashSet<String>>, Condvar)> = OnceLock::new();
    BUSY.get_or_init(|| (Mutex::new(HashSet::new()), Condvar::new()))
}

struct BusyGuard {
    key: String,
}

impl BusyGuard {
    fn acquire(key: String) -> Result<Self, String> {
        let (lock, _) = busy_table();
        let mut set = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !set.insert(key.clone()) {
            return Err("another operation is already running on this drive".into());
        }
        Ok(BusyGuard { key })
    }

    fn acquire_wait(key: String, timeout: Duration) -> Result<Self, String> {
        let (lock, cv) = busy_table();
        let deadline = Instant::now() + timeout;
        let mut set = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if set.insert(key.clone()) {
                return Ok(BusyGuard { key });
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err("another operation is already running on this drive".into());
            }
            let (next, _) = cv.wait_timeout(set, rem).unwrap_or_else(|e| e.into_inner());
            set = next;
        }
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        let (lock, cv) = busy_table();
        let mut set = lock.lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.key);
        cv.notify_all();
    }
}

fn system_conn() -> anyhow::Result<zbus::Connection> {
    dbus::system(Duration::from_secs(120))
}

fn notify_actions(
    volume_id: &str,
    summary: &str,
    body: &str,
    urgency: u8,
    icon: &str,
    actions: &[(&str, &str)],
) {
    let mut n = crate::alerts::Notifier::new();
    match n.send_actions(summary, body, urgency, icon, actions, 0) {
        Ok(id) if id > 0 => {
            let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
            if g.notif_targets.len() > 64 {
                g.notif_targets.clear();
            }
            g.notif_targets.insert(id, volume_id.to_string());
        }
        Ok(_) => {}
        Err(e) => eprintln!("coupler: drives notify: {e:#}"),
    }
}

fn parse_udisks_snapshot(
    objs: dbus::Objects,
) -> (HashMap<String, UdDrive>, HashMap<String, UdBlock>) {
    let mut drives = HashMap::new();
    let mut blocks = HashMap::new();
    for (path, ifaces) in objs {
        if let Some(dprops) = ifaces.get(dbus::UDISKS2_DRIVE) {
            drives.insert(path.clone(), UdDrive::parse(&path, dprops));
        }
        if let Some(bprops) = ifaces.get(dbus::UDISKS2_BLOCK) {
            let fs = ifaces.get(dbus::UDISKS2_FS);
            let enc = ifaces.get(dbus::UDISKS2_ENCRYPTED);
            let part = ifaces.get(dbus::UDISKS2_PARTITION);
            let has_pt = ifaces.contains_key(dbus::UDISKS2_PTABLE);
            if let Some(b) = UdBlock::parse(&path, bprops, fs, enc, part, has_pt) {
                blocks.insert(path, b);
            }
        }
    }
    (drives, blocks)
}

fn unescape_mountinfo(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn parse_mountinfo_ro_line(line: &str) -> Option<(String, bool)> {
    let (before, after) = line.split_once(" - ")?;
    let mut fields = before.split(' ');
    let mp_raw = fields.nth(4)?;
    let mount_opts = fields.next()?;
    let sb_opts = after.split(' ').nth(2).unwrap_or("");
    let ro = mount_opts.split(',').any(|o| o == "ro") || sb_opts.split(',').any(|o| o == "ro");
    Some((unescape_mountinfo(mp_raw), ro))
}

/// Where the block device `dev` (major, minor), one of whose names is in
/// `names`, is mounted. btrfs reports a made-up device number, so its
/// mounts are found by the source's name.
fn mounts_of(mountinfo: &str, dev: (u32, u32), names: &[&str]) -> Vec<String> {
    let number = format!("{}:{}", dev.0, dev.1);
    mountinfo
        .lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let mut fields = before.split(' ').skip(2);
            let here = fields.next()? == number;
            let mount_point = fields.nth(1)?;
            let source = unescape_mountinfo(after.split(' ').nth(1).unwrap_or(""));
            (here || names.contains(&source.as_str())).then(|| unescape_mountinfo(mount_point))
        })
        .collect()
}

/// Where the filesystem at UDisks2 object `path` is still mounted.
fn remaining_mounts(path: &str) -> Vec<String> {
    let Some(b) = rt()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .blocks
        .get(path)
        .cloned()
    else {
        return vec![];
    };
    let text = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let dev = b.device_number as libc::dev_t;
    let names: Vec<&str> = [b.device.as_str(), b.preferred_device.as_str()]
        .into_iter()
        .filter(|n| !n.is_empty())
        .collect();
    mounts_of(&text, (libc::major(dev), libc::minor(dev)), &names)
}

/// Reads `/proc/self/mountinfo` to determine the actual read-only mount flag
/// (checking both mount options and superblock options after ` - `).
fn mountinfo_ro_map() -> HashMap<String, bool> {
    let mut out = HashMap::new();
    let Ok(text) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return out;
    };
    for line in text.lines() {
        if let Some((mp, ro)) = parse_mountinfo_ro_line(line) {
            out.insert(mp, ro);
        }
    }
    out
}

fn rebuild_and_publish(d: &Shared, cfg: &DrivesConfig) -> Vec<Volume> {
    let now = now_ms();
    let ro_map = mountinfo_ro_map();
    let (my_gen, built, need_usage): (u64, Vec<Volume>, Vec<(String, String)>) = {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        g.next_gen += 1;
        let my_gen = g.next_gen;
        let prev = d.lock().yard.volumes().to_vec();
        // Sync actual mount RO flag from `/proc/self/mountinfo`.
        let ro_updates: Vec<(String, bool)> = g
            .blocks
            .values()
            .filter_map(|b| {
                let mp = b.mount_points.iter().find(|m| !m.is_empty())?;
                let &ro = ro_map.get(mp)?;
                Some((mp.clone(), ro))
            })
            .collect();
        for (mp, ro) in ro_updates {
            for v in &prev {
                if v.mount_point.as_deref() == Some(mp.as_str()) {
                    g.overlays.entry(v.id.clone()).or_default().mounted_ro = Some(ro);
                }
            }
        }
        let mut built = build_volumes(&g.drives, &g.blocks, cfg, &g.overlays, &prev, now);
        clear_transitioned_overlays(&mut g.overlays, &prev, &built);
        // Also populate mounted_ro for freshly appeared mounted volumes.
        for v in &mut built {
            if let Some(mp) = v.mount_point.as_deref()
                && let Some(&ro) = ro_map.get(mp)
            {
                let o = g.overlays.entry(v.id.clone()).or_default();
                o.mounted_ro = Some(ro);
                if ro {
                    v.read_only = true;
                }
            } else if let Some(o) = g.overlays.get_mut(&v.id) {
                o.mounted_ro = None;
            }
        }
        let live: HashSet<String> = built.iter().map(|v| v.id.clone()).collect();
        g.overlays.retain(|k, _| live.contains(k));
        g.held_ids.retain(|k| live.contains(k));
        g.statvfs_checked_at.retain(|(id, mp), _| {
            built
                .iter()
                .any(|v| v.id == *id && v.mount_point.as_deref() == Some(mp.as_str()))
        });
        let need_usage: Vec<(String, String)> = built
            .iter()
            .filter_map(|v| {
                let mp = v.mount_point.as_ref()?;
                let key = (v.id.clone(), mp.clone());
                let due = match g.statvfs_checked_at.get(&key) {
                    None => true,
                    Some(&ts) => now.saturating_sub(ts) >= USAGE_REFRESH_MS,
                };
                if due {
                    g.statvfs_checked_at.insert(key.clone(), now);
                    Some(key)
                } else {
                    None
                }
            })
            .collect();
        (my_gen, built, need_usage)
    };

    // Atomically check generation and publish so an older snapshot can never
    // overwrite a newer one. `publish_lock` is never held while locking `rt()`.
    {
        let mut last_gen = publish_lock().lock().unwrap_or_else(|e| e.into_inner());
        if my_gen >= *last_gen {
            *last_gen = my_gen;
            update(d, |y| {
                // Clear unlock prompt if its volume disappeared, unlocked, or expired.
                if let Some(p) = y.unlock_prompt() {
                    let expired = p.deadline_ms.is_some_and(|dl| now >= dl);
                    let still_locked = built.iter().any(|v| {
                        (v.id == p.volume_id || v.object_path == p.object_path)
                            && v.encrypted
                            && !v.unlocked
                    });
                    if expired || !still_locked {
                        y.set_unlock_prompt(None);
                    }
                }
                y.set_volumes(built.clone());
            });
        }
    }

    if !need_usage.is_empty() {
        let d2 = d.clone();
        std::thread::spawn(move || {
            let mut changed = false;
            for (id, mp) in need_usage {
                if let Some((_total, used)) = crate::flush::statvfs_usage(&mp) {
                    let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
                    let o = g.overlays.entry(id).or_default();
                    if o.used_bytes != Some(used) {
                        o.used_bytes = Some(used);
                        changed = true;
                    }
                }
            }
            if changed {
                let cfg = d2.lock().yard.config().drives.clone();
                rebuild_and_publish(&d2, &cfg);
            }
        });
    }
    built
}

/// Forces a fresh `statvfs` usage scan for all mounted volumes (called when
/// the drawer opens).
pub fn refresh_usage(d: &Shared) {
    let cfg = d.lock().yard.config().drives.clone();
    if !cfg.enabled {
        return;
    }
    rt().lock()
        .unwrap_or_else(|e| e.into_inner())
        .statvfs_checked_at
        .clear();
    rebuild_and_publish(d, &cfg);
}

/// The session's path, or `Err` when logind could not say.
fn session_path(conn: &zbus::Connection) -> Result<Option<String>, ()> {
    dbus::login1_session_path(conn).map_err(|_| ())
}

/// Sleeps until process `pid` exits, or for `at_most`.
fn wait_for_exit(pid: u32, at_most: Duration) {
    let Some(fd) = crate::calls::pidfd_open(pid) else {
        // Gone already, or no pidfd: look again shortly.
        std::thread::sleep(Duration::from_millis(500));
        return;
    };
    let mut p = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd on a descriptor we own.
    unsafe { libc::poll(&mut p, 1, at_most.as_millis() as libc::c_int) };
}

/// Follows a lock until something says it is over. logind's hint has a
/// signal, which the watcher in [`run`] already gets; a lock screen without
/// one is followed by its process. Only a state nobody could read is retried
/// on a timer.
fn follow_lock(d: &Shared, state: LockState) {
    if matches!(state, LockState::Unlocked | LockState::Hint) {
        return;
    }
    {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        if g.lock_followed {
            return;
        }
        g.lock_followed = true;
    }
    let d = d.clone();
    std::thread::spawn(move || {
        let mut state = state;
        let mut conn = None;
        loop {
            match state {
                LockState::Compositor => std::thread::sleep(Duration::from_secs(2)),
                LockState::Locker(pid) => wait_for_exit(pid, Duration::from_secs(60)),
                LockState::Unknown => {
                    conn = None;
                    std::thread::sleep(Duration::from_secs(5));
                }
                LockState::Unlocked | LockState::Hint => break,
            }
            if conn.is_none() {
                conn = system_conn().ok();
            }
            state = match &conn {
                Some(c) => rescan(&d, c, session_path(c)),
                None => LockState::Unknown,
            };
        }
        rt().lock().unwrap_or_else(|e| e.into_inner()).lock_followed = false;
        // A new lock that began before the flag was cleared found it set.
        if let Some(c) = &conn {
            let session = session_path(c);
            let now = crate::lock_guard::state(
                Some(c),
                session.as_ref().map(|s| s.as_deref()).map_err(|_| ()),
            );
            follow_lock(&d, now);
        }
    });
}

fn rescan(d: &Shared, conn: &zbus::Connection, session: Result<Option<String>, ()>) -> LockState {
    let cfg = d.lock().yard.config().drives.clone();
    if !cfg.enabled {
        update(d, |y| {
            y.set_session_locked(false);
            y.set_volumes(vec![]);
            y.set_unlock_prompt(None);
        });
        return LockState::Unlocked;
    }
    let session = session.as_ref().map(|s| s.as_deref()).map_err(|_| ());
    let lock = crate::lock_guard::state(Some(conn), session);
    let locked = lock.is_locked();
    let was_locked = d.lock().yard.session_locked();
    update(d, |y| {
        y.set_session_locked(locked);
    });
    follow_lock(d, lock);

    let fetch_gen = {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        g.next_bus_gen += 1;
        g.next_bus_gen
    };
    let Ok(objs) = dbus::udisks_objects(conn) else {
        return lock;
    };
    let (drives, blocks) = parse_udisks_snapshot(objs);
    let (new_ids, is_boot, relock_paths) = {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        let first_boot = !g.booted;
        if fetch_gen >= g.last_bus_gen {
            g.last_bus_gen = fetch_gen;
            g.drives = drives;
            g.blocks = blocks;
        }
        let now_inst = Instant::now();
        g.cancelled_unlocks.retain(|_, exp| *exp > now_inst);
        let prev = d.lock().yard.volumes().to_vec();
        let vols = build_volumes(&g.drives, &g.blocks, &cfg, &g.overlays, &prev, now_ms());
        let mut new_ids = Vec::new();
        let mut relock_paths = Vec::new();
        // The object path too: a stick swapped for its clone (one UUID, a new
        // block device) between two scans is a new drive.
        let known = |v: &Volume| format!("{} {}", v.id, v.object_path);
        let live: HashSet<String> = vols.iter().map(known).collect();
        g.known_ids.retain(|k| live.contains(k));
        for v in &vols {
            if g.cancelled_unlocks.contains_key(&v.object_path) {
                if v.unlocked {
                    relock_paths.push(v.object_path.clone());
                }
                continue;
            }
            if g.known_ids.insert(known(v)) && !first_boot {
                new_ids.push(v.clone());
            }
        }
        g.booted = true;
        (new_ids, first_boot, relock_paths)
    };
    let published = rebuild_and_publish(d, &cfg);

    for obj_path in relock_paths {
        let d2 = d.clone();
        std::thread::spawn(move || {
            if let Ok(conn) = system_conn() {
                cleanup_cancelled_unlock(&d2, &conn, &obj_path, true);
            }
        });
    }

    // On unlocked edge, remind the user about drives held while locked.
    if was_locked && !locked {
        let held: Vec<Volume> = {
            let g = rt().lock().unwrap_or_else(|e| e.into_inner());
            published
                .iter()
                .filter(|v| g.held_ids.contains(&v.id) && !v.is_mounted())
                .cloned()
                .collect()
        };
        for v in held {
            if cfg.notify {
                let actions = if v.encrypted && !v.unlocked {
                    vec![("unlock", "Unlock"), ("ignore", "Ignore")]
                } else {
                    vec![
                        ("mount", "Mount"),
                        ("mount_ro", "Read-only"),
                        ("ignore", "Ignore"),
                    ]
                };
                notify_actions(
                    &v.id,
                    &format!("{} connected while locked", v.label),
                    &format!(
                        "{} ({}) is ready to review.",
                        v.device,
                        format_bytes(v.size_bytes)
                    ),
                    1,
                    "drive-removable-media-usb",
                    &actions,
                );
            }
        }
    }

    if is_boot {
        return lock;
    }

    for v in new_ids {
        if v.is_mounted() {
            continue;
        }
        let want_auto = v.rule_auto_mount.unwrap_or(cfg.auto_mount);
        let read_only = v.rule_read_only;
        if locked {
            match cfg.while_locked {
                LockedPolicy::KnownOnly if v.rule_matched && !v.encrypted && want_auto => {
                    let d2 = d.clone();
                    let vid = v.id.clone();
                    let label = v.label.clone();
                    let notify_ok = cfg.notify;
                    std::thread::spawn(move || {
                        if let Err(e) = mount_auto(&d2, &vid, read_only) {
                            eprintln!("coupler: auto-mount {label}: {e}");
                            if notify_ok {
                                notify_actions(
                                    &vid,
                                    &format!("Cannot mount {label}"),
                                    &e,
                                    2,
                                    "drive-removable-media-usb",
                                    &[],
                                );
                            }
                        }
                    });
                }
                LockedPolicy::Hold | LockedPolicy::KnownOnly => {
                    let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
                    g.held_ids.insert(v.id.clone());
                    let o = g.overlays.entry(v.id.clone()).or_default();
                    o.state = Some(VolumeState::HeldWhileLocked);
                    o.held_reason = Some("Inserted while screen was locked".into());
                    drop(g);
                    rebuild_and_publish(d, &cfg);
                }
                LockedPolicy::Deny => {}
            }
            continue;
        }
        if v.encrypted && !v.unlocked {
            if cfg.notify {
                notify_actions(
                    &v.id,
                    &format!("Encrypted drive: {}", v.label),
                    &format!("{} ({}) is locked.", v.device, format_bytes(v.size_bytes)),
                    1,
                    "drive-removable-media-usb",
                    &[("unlock", "Unlock")],
                );
            }
            continue;
        }
        if want_auto {
            let d2 = d.clone();
            let vid = v.id.clone();
            let label = v.label.clone();
            let size = v.size_bytes;
            let notify_ok = cfg.notify;
            let open_on_mount = v.rule_open_on_mount;
            std::thread::spawn(move || match mount_auto(&d2, &vid, read_only) {
                Ok(mp) => {
                    if open_on_mount {
                        open_path(&d2, &mp);
                    } else if notify_ok {
                        notify_actions(
                            &vid,
                            &format!("Mounted {label}"),
                            &format!("{mp} ({})", format_bytes(size)),
                            0,
                            "drive-removable-media-usb",
                            &[("open", "Open"), ("eject", "Eject")],
                        );
                    }
                }
                Err(e) => {
                    eprintln!("coupler: auto-mount {label}: {e}");
                    if notify_ok {
                        notify_actions(
                            &vid,
                            &format!("Cannot mount {label}"),
                            &e,
                            2,
                            "drive-removable-media-usb",
                            &[],
                        );
                    }
                }
            });
        }
    }
    lock
}

/// Immediately re-applies `[drives]` configuration after a config file reload.
pub fn reload_config(d: &Shared) {
    let cfg = d.lock().yard.config().drives.clone();
    if !cfg.enabled {
        {
            let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
            g.was_enabled = false;
            g.booted = false;
            g.drives.clear();
            g.blocks.clear();
            g.overlays.clear();
            g.known_ids.clear();
            g.held_ids.clear();
            g.statvfs_checked_at.clear();
        }
        update(d, |y| {
            y.set_session_locked(false);
            y.set_volumes(vec![]);
            y.set_unlock_prompt(None);
        });
        return;
    }
    let was_disabled = {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        let was_off = !g.was_enabled;
        g.was_enabled = true;
        if was_off {
            g.booted = false;
        }
        was_off
    };
    let d2 = d.clone();
    std::thread::spawn(move || {
        if let Ok(conn) = system_conn() {
            rescan(&d2, &conn, session_path(&conn));
        } else if !was_disabled {
            let cfg = d2.lock().yard.config().drives.clone();
            rebuild_and_publish(&d2, &cfg);
        }
    });
}

fn find_volume(d: &Shared, query: &str) -> Result<Volume, String> {
    let st = d.lock();
    let vols = st.yard.volumes();
    if let Some(v) = vols
        .iter()
        .find(|v| v.id == query || v.object_path == query || v.device == query)
    {
        return Ok(v.clone());
    }
    let q = query.to_ascii_lowercase();
    let hits: Vec<&Volume> = vols
        .iter()
        .filter(|v| {
            v.label.to_ascii_lowercase().contains(&q)
                || v.uuid
                    .as_deref()
                    .is_some_and(|u| u.eq_ignore_ascii_case(query))
                || v.mount_point.as_deref().is_some_and(|m| m == query)
        })
        .collect();
    match hits.as_slice() {
        [v] => Ok((*v).clone()),
        [] => Err(format!("no removable drive matches `{query}`")),
        many => Err(format!(
            "`{query}` matches {}; specify its id",
            many.iter()
                .map(|v| v.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn set_error(d: &Shared, id: &str, msg: Option<String>) {
    {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        let o = g.overlays.entry(id.to_string()).or_default();
        o.error = msg.clone();
        o.state = if msg.is_some() {
            Some(VolumeState::Error)
        } else {
            None
        };
    }
    let cfg = d.lock().yard.config().drives.clone();
    rebuild_and_publish(d, &cfg);
}

fn find_volume_by_object(d: &Shared, object_path: &str) -> Option<Volume> {
    d.lock()
        .yard
        .volumes()
        .iter()
        .find(|v| v.object_path == object_path)
        .cloned()
}

fn refresh_from_bus(d: &Shared, conn: &zbus::Connection) {
    let cfg = d.lock().yard.config().drives.clone();
    let fetch_gen = {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        g.next_bus_gen += 1;
        g.next_bus_gen
    };
    if let Ok(objs) = dbus::udisks_objects(conn) {
        let (drives, blocks) = parse_udisks_snapshot(objs);
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        if fetch_gen >= g.last_bus_gen {
            g.last_bus_gen = fetch_gen;
            g.drives = drives;
            g.blocks = blocks;
        }
    }
    rebuild_and_publish(d, &cfg);
}

fn verify_ro_if_required(label: &str, mp: &str, required_ro: bool) -> Result<(), String> {
    if !required_ro {
        return Ok(());
    }
    if mp.is_empty() {
        return Err(format!(
            "{label} mount point unknown; cannot verify read-only mode"
        ));
    }
    let ro_map = mountinfo_ro_map();
    if ro_map.get(mp).copied() != Some(true) {
        return Err(format!(
            "{label} is mounted read-write, but read-only is required"
        ));
    }
    Ok(())
}

/// Mounts a removable volume via UDisks2 (preserving `/media/<label>` from
/// `60-udisks2-media.rules`), enforcing per-UUID `read_only = true` rules
/// (including rules keyed by an encrypted container's inner FS UUID) and
/// treating `AlreadyMounted` races as success when mount mode matches.
pub fn mount(d: &Shared, query: &str, read_only: bool) -> Result<String, String> {
    mount_inner(d, query, read_only, None)
}

/// Auto-mount variant that waits briefly for sibling partitions or multi-slot
/// readers sharing the same `drive_key()` to finish mounting.
fn mount_auto(d: &Shared, query: &str, read_only: bool) -> Result<String, String> {
    mount_inner(d, query, read_only, Some(AUTO_MOUNT_WAIT))
}

fn mount_inner(
    d: &Shared,
    query: &str,
    read_only: bool,
    wait: Option<Duration>,
) -> Result<String, String> {
    let v = find_volume(d, query)?;
    let effective_ro = read_only || v.rule_read_only;
    if let Some(mp) = v.mount_point.clone() {
        verify_ro_if_required(&v.label, &mp, effective_ro)?;
        return Ok(mp);
    }
    if v.encrypted && !v.unlocked {
        return Err(format!("{} is encrypted; unlock it first", v.label));
    }
    let _busy = match wait {
        Some(t) => BusyGuard::acquire_wait(v.drive_key().to_string(), t)?,
        None => BusyGuard::acquire(v.drive_key().to_string())?,
    };
    let res = (|| -> Result<String, String> {
        let conn = system_conn().map_err(|e| format!("system bus: {e:#}"))?;
        let mp = match dbus::udisks_mount(&conn, v.fs_object_path(), effective_ro) {
            Ok(mp) => mp,
            Err(e) if format!("{e:#}").contains("AlreadyMounted") => {
                refresh_from_bus(d, &conn);
                let mp = d
                    .lock()
                    .yard
                    .volume(&v.id)
                    .and_then(|vol| vol.mount_point.clone())
                    .unwrap_or_default();
                verify_ro_if_required(&v.label, &mp, effective_ro)?;
                mp
            }
            Err(e) => return Err(format!("mount failed: {e:#}")),
        };
        {
            let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
            g.held_ids.remove(&v.id);
            let o = g.overlays.entry(v.id.clone()).or_default();
            o.state = None;
            o.held_reason = None;
            o.error = None;
            o.ignored_while_locked = false;
            o.used_bytes = None;
        }
        refresh_from_bus(d, &conn);
        Ok(mp)
    })();
    if let Err(ref e) = res {
        set_error(d, &v.id, Some(e.clone()));
    }
    res
}

fn spawn_blocker_watcher(d: Shared) {
    {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        if g.watcher_running {
            return;
        }
        g.watcher_running = true;
    }
    std::thread::spawn(move || {
        let started = Instant::now();
        let mut delay = Duration::from_secs(1);
        loop {
            std::thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_secs(5));
            let expired = started.elapsed() >= Duration::from_secs(300);
            let blocked: Vec<(String, String)> = d
                .lock()
                .yard
                .volumes()
                .iter()
                .filter(|v| v.state == VolumeState::EjectBlocked)
                .filter_map(|v| Some((v.id.clone(), v.mount_point.clone()?)))
                .collect();
            if blocked.is_empty() || expired {
                let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
                let still_blocked = d
                    .lock()
                    .yard
                    .volumes()
                    .iter()
                    .any(|v| v.state == VolumeState::EjectBlocked);
                if !still_blocked || expired {
                    g.watcher_running = false;
                    return;
                }
                continue;
            }
            let mut changed = false;
            for (id, mp) in blocked {
                let handles = crate::handles::scan(&mp);
                let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
                if let Some(o) = g.overlays.get_mut(&id)
                    && o.state == Some(VolumeState::EjectBlocked)
                {
                    if handles.is_empty() {
                        o.state = None;
                        o.blockers.clear();
                        o.error = None;
                        changed = true;
                    } else if o.blockers != handles {
                        o.blockers = handles;
                        changed = true;
                    }
                }
            }
            if changed {
                let cfg = d.lock().yard.config().drives.clone();
                rebuild_and_publish(&d, &cfg);
            }
        }
    });
}

/// Read-only handle scan for `coupler drive handles` (never mutates state).
pub fn query_handles(d: &Shared, query: &str) -> Result<Vec<OpenHandle>, String> {
    let v = find_volume(d, query)?;
    let Some(mp) = v.mount_point else {
        return Ok(vec![]);
    };
    Ok(crate::handles::scan(&mp))
}

/// Refreshes open handles for a volume that is already `EjectBlocked`.
pub fn refresh_handles(d: &Shared, query: &str) -> Result<Vec<OpenHandle>, String> {
    let v = find_volume(d, query)?;
    let Some(mp) = v.mount_point else {
        return Ok(vec![]);
    };
    let handles = crate::handles::scan(&mp);
    let was_blocked = v.state == VolumeState::EjectBlocked;
    if was_blocked {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        let o = g.overlays.entry(v.id.clone()).or_default();
        if handles.is_empty() {
            o.state = None;
            o.blockers.clear();
            o.error = None;
        } else {
            o.blockers = handles.clone();
            o.error = Some(format!(
                "held open by {} (PID {})",
                handles[0].app, handles[0].pid
            ));
        }
        drop(g);
        let cfg = d.lock().yard.config().drives.clone();
        rebuild_and_publish(d, &cfg);
        if !handles.is_empty() {
            spawn_blocker_watcher(d.clone());
        }
    }
    Ok(handles)
}

fn pick_eject_volume(d: &Shared, query: Option<&str>, quick: bool) -> Result<Volume, String> {
    if let Some(q) = query {
        return find_volume(d, q);
    }
    if !quick {
        return Err("specify a volume id (or pass --quick when one drive is mounted)".into());
    }
    let st = d.lock();
    let mounted: Vec<Volume> = st
        .yard
        .volumes()
        .iter()
        .filter(|v| v.is_mounted())
        .cloned()
        .collect();
    match mounted.as_slice() {
        [v] => Ok(v.clone()),
        [] => Err("no mounted removable drive to eject".into()),
        many => Err(format!(
            "{} drives mounted ({}); specify which to eject",
            many.len(),
            many.iter()
                .map(|v| v.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Safely flushes, unmounts, locks (if encrypted), and powers off or ejects.
/// Returns `(volume_id, message)` so CLI callers match the exact volume id.
/// When the volume is mounted and unblocked, starts flushing asynchronously
/// and replies `"flushing <label>"` so long flushes never time out the socket.
pub fn eject(
    d: &Shared,
    query: Option<&str>,
    lazy: bool,
    quick: bool,
) -> Result<(String, String), String> {
    let v = pick_eject_volume(d, query, quick)?;
    let cfg = d.lock().yard.config().drives.clone();
    let busy = BusyGuard::acquire(v.drive_key().to_string())?;

    if let Some(mp) = v.mount_point.clone()
        && !lazy
    {
        let handles = crate::handles::scan(&mp);
        if !handles.is_empty() {
            let count = handles.len();
            let top = handles[0].app.clone();
            let pid = handles[0].pid;
            {
                let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
                let o = g.overlays.entry(v.id.clone()).or_default();
                o.state = Some(VolumeState::EjectBlocked);
                o.blockers = handles;
                o.error = Some(format!("held open by {top} (PID {pid})"));
            }
            rebuild_and_publish(d, &cfg);
            spawn_blocker_watcher(d.clone());
            if cfg.notify {
                notify_actions(
                    &v.id,
                    &format!("Cannot eject {}", v.label),
                    &format!(
                        "Held open by {top} (PID {pid}) and {} other(s).",
                        count.saturating_sub(1)
                    ),
                    2,
                    "drive-removable-media-usb",
                    &[],
                );
            }
            return Err(format!("{} is held open by {top} (PID {pid})", v.label));
        }
    }

    if v.is_mounted() {
        {
            let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
            let o = g.overlays.entry(v.id.clone()).or_default();
            o.state = Some(VolumeState::Flushing);
            o.blockers.clear();
            o.error = None;
        }
        rebuild_and_publish(d, &cfg);
        let d2 = d.clone();
        let vid = v.id.clone();
        let label = v.label.clone();
        std::thread::spawn(move || {
            let _busy = busy;
            if let Err(e) = finish_eject(&d2, &v, &cfg, lazy, quick) {
                handle_eject_error(&d2, &v, &cfg, e);
            }
        });
        return Ok((vid, format!("flushing {label}")));
    }

    let vid = v.id.clone();
    finish_eject(d, &v, &cfg, lazy, quick).map(|msg| (vid, msg))
}

fn finish_eject(
    d: &Shared,
    v: &Volume,
    cfg: &DrivesConfig,
    lazy: bool,
    quick: bool,
) -> Result<String, String> {
    let conn = system_conn().map_err(|e| format!("system bus: {e:#}"))?;
    let mut sync_failed = false;

    if let Some(mp) = v.mount_point.clone() {
        let sysfs = v
            .backing_device
            .as_deref()
            .or(Some(v.device.as_str()))
            .and_then(crate::flush::resolve_sysfs_name);
        let sysfs_ref = sysfs
            .as_ref()
            .map(|(disk, part)| (disk.as_str(), part.as_deref()));
        let d_prog = d.clone();
        let vid = v.id.clone();
        let cfg_prog = cfg.clone();
        if let Err(e) = crate::flush::sync_with_progress(&mp, sysfs_ref, |fp| {
            {
                let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
                let o = g.overlays.entry(vid.clone()).or_default();
                o.state = Some(VolumeState::Flushing);
                o.flush = Some(fp);
            }
            rebuild_and_publish(&d_prog, &cfg_prog);
        }) {
            if !lazy {
                return Err(e);
            }
            sync_failed = true;
        }

        if let Err(e) = dbus::udisks_unmount(&conn, v.fs_object_path(), lazy) {
            if !lazy {
                let handles = crate::handles::scan(&mp);
                if !handles.is_empty() {
                    let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
                    let o = g.overlays.entry(v.id.clone()).or_default();
                    o.state = Some(VolumeState::EjectBlocked);
                    o.blockers = handles;
                    o.flush = None;
                    o.error = Some("target is busy".into());
                    drop(g);
                    rebuild_and_publish(d, cfg);
                    spawn_blocker_watcher(d.clone());
                    return Err(format!("{} is busy", v.label));
                }
            }
            return Err(format!("unmount failed: {e:#}"));
        }
        // Snapshot the unmounted state before Lock/PowerOff so a late unmount
        // signal cannot wipe a subsequent Lock/PowerOff error.
        refresh_from_bus(d, &conn);
    }

    // `Unmount` undoes one mount. A second one (a bind, a btrfs subvolume)
    // still has the drive in use.
    let elsewhere = remaining_mounts(v.fs_object_path());

    if v.encrypted && v.unlocked && elsewhere.is_empty() {
        dbus::udisks_lock(&conn, &v.object_path).map_err(|e| format!("lock failed: {e:#}"))?;
        refresh_from_bus(d, &conn);
    }

    refresh_from_bus(d, &conn);
    let mut siblings = {
        let g = rt().lock().unwrap_or_else(|e| e.into_inner());
        active_drive_siblings(&g.drives, &g.blocks, v)
    };
    siblings.extend(elsewhere);

    let powered_off = if !quick && !lazy && siblings.is_empty() && !v.drive_path.is_empty() {
        if v.can_power_off {
            dbus::udisks_power_off(&conn, &v.drive_path)
                .map_err(|e| format!("power off failed: {e:#}"))?;
            true
        } else if v.ejectable {
            dbus::udisks_eject(&conn, &v.drive_path).map_err(|e| format!("eject failed: {e:#}"))?;
            true
        } else {
            false
        }
    } else {
        false
    };

    {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        let o = g.overlays.entry(v.id.clone()).or_default();
        o.state = None;
        o.flush = None;
        o.blockers.clear();
        o.error = None;
        o.used_bytes = None;
    }
    refresh_from_bus(d, &conn);

    let (summary, body) = if lazy || sync_failed {
        (
            format!("Detached {}", v.label),
            "Writes may still be pending; wait before unplugging.".into(),
        )
    } else if !siblings.is_empty() {
        (
            format!("Unmounted {}", v.label),
            format!(
                "{} still active on this drive; do not unplug.",
                siblings.join(", ")
            ),
        )
    } else if powered_off || (!quick && siblings.is_empty()) {
        (
            format!("Safe to remove {}", v.label),
            "All writes flushed and unmounted.".into(),
        )
    } else {
        (
            format!("Unmounted {}", v.label),
            "All writes flushed; drive remains powered.".into(),
        )
    };
    if cfg.notify {
        notify_actions(
            &v.id,
            &summary,
            &body,
            if lazy || !siblings.is_empty() { 1 } else { 0 },
            "drive-removable-media-usb",
            &[],
        );
    }
    Ok(format!("{summary}: {body}"))
}

fn handle_eject_error(d: &Shared, v: &Volume, cfg: &DrivesConfig, e: String) {
    let blocked = rt()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .overlays
        .get(&v.id)
        .is_some_and(|o| o.state == Some(VolumeState::EjectBlocked));
    if !blocked {
        {
            let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
            let o = g.overlays.entry(v.id.clone()).or_default();
            o.flush = None;
            o.state = Some(VolumeState::Error);
            o.error = Some(e.clone());
        }
        rebuild_and_publish(d, cfg);
    }
    if cfg.notify {
        notify_actions(
            &v.id,
            &format!("Cannot eject {}", v.label),
            &e,
            2,
            "drive-removable-media-usb",
            &[],
        );
    }
}

/// Locks an unmounted encrypted container.
pub fn lock(d: &Shared, query: &str) -> Result<String, String> {
    let v = find_volume(d, query)?;
    if !v.encrypted {
        return Err(format!("{} is not encrypted", v.label));
    }
    if v.is_mounted() {
        return Err(format!(
            "{} is still mounted; eject or unmount first",
            v.label
        ));
    }
    let _busy = BusyGuard::acquire(v.drive_key().to_string())?;
    let conn = system_conn().map_err(|e| format!("system bus: {e:#}"))?;
    dbus::udisks_lock(&conn, &v.object_path).map_err(|e| format!("lock failed: {e:#}"))?;
    refresh_from_bus(d, &conn);
    Ok(format!("locked {}", v.label))
}

fn spawn_prompt_deadline_timer(
    d: &Shared,
    vid: String,
    obj_path: String,
    deadline_ms: u64,
    wait: Duration,
) {
    let d2 = d.clone();
    std::thread::spawn(move || {
        std::thread::sleep(wait);
        update(&d2, |y| {
            if let Some(p) = y.unlock_prompt()
                && (p.volume_id == vid || p.object_path == obj_path)
                && p.deadline_ms == Some(deadline_ms)
            {
                y.set_unlock_prompt(None);
            }
        });
    });
}

/// Opens the encrypted-volume unlock prompt overlay in the drawer with a 120s
/// deadline that auto-clears if unused.
pub fn prompt_unlock(d: &Shared, query: &str) -> Result<(), String> {
    let v = find_volume(d, query)?;
    if !v.encrypted || v.unlocked {
        return Err(format!("{} is not a locked encrypted volume", v.label));
    }
    let deadline_ms = now_ms() + 120_000;
    let vid = v.id.clone();
    let obj_path = v.object_path.clone();
    let prompt = UnlockPrompt {
        volume_id: v.id,
        object_path: v.object_path,
        label: v.label,
        device: v.device,
        uuid: v.uuid,
        encryption_label: v.encryption_label,
        broker_secret: v.broker_secret,
        error: None,
        busy: false,
        deadline_ms: Some(deadline_ms),
    };
    update(d, |y| {
        y.set_unlock_prompt(Some(prompt));
    });
    spawn_prompt_deadline_timer(d, vid, obj_path, deadline_ms, Duration::from_secs(120));
    Ok(())
}

/// Cancels the prompted unlock (or all active unlocks if none is prompted)
/// AND sends SIGTERM to the broker process group so its helper terminates too.
pub fn cancel_unlock(d: &Shared) {
    let prompt_vid = d.lock().yard.unlock_prompt().map(|p| p.volume_id.clone());
    let pgids: Vec<u32> = {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(vid) = prompt_vid {
            g.active_unlocks
                .remove(&vid)
                .into_iter()
                .filter_map(|u| {
                    u.cancel.store(true, Ordering::SeqCst);
                    *u.child_pid.lock().unwrap_or_else(|e| e.into_inner())
                })
                .collect()
        } else {
            g.active_unlocks
                .drain()
                .filter_map(|(_, u)| {
                    u.cancel.store(true, Ordering::SeqCst);
                    *u.child_pid.lock().unwrap_or_else(|e| e.into_inner())
                })
                .collect()
        }
    };
    for pgid in pgids {
        if pgid > 1 {
            unsafe {
                libc::kill(-(pgid as libc::pid_t), libc::SIGTERM);
            }
        }
    }
    update(d, |y| {
        y.set_unlock_prompt(None);
    });
}

fn is_object_unlocked_on_bus(conn: &zbus::Connection, object_path: &str) -> bool {
    let Ok(objs) = dbus::udisks_objects(conn) else {
        return false;
    };
    let (_, blocks) = parse_udisks_snapshot(objs);
    blocks
        .get(object_path)
        .is_some_and(|b| !b.cleartext_device.is_empty())
        || blocks
            .values()
            .any(|b| b.crypto_backing_device == object_path)
}

fn cleanup_cancelled_unlock(
    d: &Shared,
    conn: &zbus::Connection,
    object_path: &str,
    clear_marker_if_locked: bool,
) {
    refresh_from_bus(d, conn);
    let cur = find_volume_by_object(d, object_path);
    let mut locked_now = cur.as_ref().is_none_or(|cv| !cv.unlocked);
    if let Some(cv) = cur {
        if let Some(ct) = cv.cleartext_object.as_deref()
            && cv.is_mounted()
        {
            let _ = dbus::udisks_unmount(conn, ct, false);
        }
        if cv.unlocked {
            let _ = dbus::udisks_lock(conn, object_path);
        }
        refresh_from_bus(d, conn);
        locked_now = find_volume_by_object(d, object_path).is_none_or(|v| !v.unlocked);
    }
    if clear_marker_if_locked && locked_now {
        rt().lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled_unlocks
            .remove(object_path);
    }
}

fn mark_cancelled_and_cleanup(d: &Shared, conn: &zbus::Connection, object_path: &str) {
    {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        g.cancelled_unlocks.insert(
            object_path.to_string(),
            Instant::now() + Duration::from_secs(15),
        );
    }
    cleanup_cancelled_unlock(d, conn, object_path, false);
    // Re-check once after 4 s in case udisksd finishes LUKS2 key derivation
    // after the broker helper was killed, then clear the marker so later
    // external unlocks are not undone.
    let d2 = d.clone();
    let obj = object_path.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        let still_marked = rt()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled_unlocks
            .get(&obj)
            .is_some_and(|exp| *exp > Instant::now());
        if still_marked {
            if let Ok(conn) = system_conn() {
                cleanup_cancelled_unlock(&d2, &conn, &obj, true);
            }
            rt().lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancelled_unlocks
                .remove(&obj);
        }
    });
}

/// Unlocks an encrypted volume via credential-broker or explicit passphrase.
pub fn unlock(
    d: &Shared,
    query: &str,
    passphrase: Option<SecretString>,
    use_broker: bool,
) -> Result<String, String> {
    let v = find_volume(d, query)?;
    if !v.encrypted {
        return Err(format!("{} is not encrypted", v.label));
    }
    let cfg = d.lock().yard.config().drives.clone();
    let initial_ro = v.rule_read_only;
    let broker_secret = v.broker_secret.clone();

    let _busy = BusyGuard::acquire(v.drive_key().to_string())?;
    let cancel = Arc::new(AtomicBool::new(false));
    let child_pid = Arc::new(Mutex::new(None));
    let token = {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        g.cancelled_unlocks.remove(&v.object_path);
        g.next_unlock_token += 1;
        let token = g.next_unlock_token;
        g.active_unlocks.insert(
            v.id.clone(),
            ActiveUnlock {
                token,
                cancel: cancel.clone(),
                child_pid: child_pid.clone(),
            },
        );
        token
    };

    let set_prompt_busy = |busy: bool, err: Option<String>| -> bool {
        let current = d.lock().yard.unlock_prompt().cloned();
        if let Some(mut p) = current
            && (p.volume_id == v.id || p.object_path == v.object_path)
        {
            p.busy = busy;
            p.error = err;
            let (wait, deadline_ms) = if busy {
                (Duration::from_secs(130), now_ms() + 130_000)
            } else {
                (Duration::from_secs(120), now_ms() + 120_000)
            };
            p.deadline_ms = Some(deadline_ms);
            let vid = p.volume_id.clone();
            let obj = p.object_path.clone();
            update(d, |y| {
                y.set_unlock_prompt(Some(p));
            });
            spawn_prompt_deadline_timer(d, vid, obj, deadline_ms, wait);
            true
        } else {
            false
        }
    };
    set_prompt_busy(true, None);
    let mut unlocked_for_mount = false;
    let mut latest_id = v.id.clone();

    let clear_prompt = || {
        update(d, |y| {
            if y.unlock_prompt()
                .is_some_and(|p| p.volume_id == v.id || p.object_path == v.object_path)
            {
                y.set_unlock_prompt(None);
            }
        });
    };

    let res = (|| -> Result<String, String> {
        let conn = system_conn().map_err(|e| format!("system bus: {e:#}"))?;
        let unlocked_path: Option<String> = if !v.unlocked {
            let unlock_res: Result<Option<String>, BrokerErr> = if use_broker {
                match broker_secret.as_deref() {
                    Some(secret) => unlock_via_broker(
                        &conn,
                        &v.object_path,
                        &v.label,
                        secret,
                        initial_ro,
                        token,
                        &cancel,
                        &child_pid,
                    )
                    .map(|()| {
                        refresh_from_bus(d, &conn);
                        find_volume_by_object(d, &v.object_path)
                            .and_then(|vol| vol.cleartext_object)
                    }),
                    None => Err(BrokerErr::Failed(
                        "no luks_broker_secret configured for this UUID".to_string(),
                    )),
                }
            } else {
                match passphrase {
                    Some(pw) => dbus::udisks_unlock(&conn, &v.object_path, pw.as_str(), initial_ro)
                        .map(Some)
                        .map_err(|e| BrokerErr::Failed(format!("unlock failed: {e:#}"))),
                    None => Err(BrokerErr::Failed("passphrase required".into())),
                }
            };
            match unlock_res {
                Ok(p) => {
                    if cancel.load(Ordering::SeqCst) {
                        mark_cancelled_and_cleanup(d, &conn, &v.object_path);
                        return Err("unlock cancelled".into());
                    }
                    p
                }
                Err(BrokerErr::ExternalUnlock)
                | Err(BrokerErr::TimedOut {
                    already_unlocked: true,
                }) => {
                    refresh_from_bus(d, &conn);
                    clear_prompt();
                    return Ok(format!("{} already unlocked", v.label));
                }
                Err(BrokerErr::Cancelled { already_unlocked }) => {
                    if already_unlocked {
                        refresh_from_bus(d, &conn);
                    } else {
                        mark_cancelled_and_cleanup(d, &conn, &v.object_path);
                    }
                    return Err("unlock cancelled".into());
                }
                Err(BrokerErr::TimedOut {
                    already_unlocked: false,
                }) => {
                    mark_cancelled_and_cleanup(d, &conn, &v.object_path);
                    return Err("broker unlock timed out".into());
                }
                Err(BrokerErr::Failed(e)) => {
                    if cancel.load(Ordering::SeqCst) {
                        if is_object_unlocked_on_bus(&conn, &v.object_path) {
                            refresh_from_bus(d, &conn);
                        } else {
                            mark_cancelled_and_cleanup(d, &conn, &v.object_path);
                        }
                        return Err("unlock cancelled".into());
                    }
                    if is_object_unlocked_on_bus(&conn, &v.object_path) {
                        refresh_from_bus(d, &conn);
                        clear_prompt();
                        return Ok(format!("{} already unlocked", v.label));
                    }
                    return Err(e);
                }
            }
        } else {
            v.cleartext_object.clone()
        };

        // Re-fetch volume by object_path so ID changes (outer container with no
        // UUID) and inner-FS-UUID read_only rules are both applied accurately.
        refresh_from_bus(d, &conn);
        let current_vol = find_volume_by_object(d, &v.object_path);
        if let Some(ref cv) = current_vol {
            latest_id = cv.id.clone();
        }
        let mount_ro = initial_ro || current_vol.as_ref().is_some_and(|vol| vol.rule_read_only);
        unlocked_for_mount = unlocked_path.is_some();

        let mp = match unlocked_path {
            Some(ref ct) => match dbus::udisks_mount(&conn, ct, mount_ro) {
                Ok(mp) => mp,
                Err(e) if format!("{e:#}").contains("AlreadyMounted") => {
                    if cancel.load(Ordering::SeqCst) {
                        mark_cancelled_and_cleanup(d, &conn, &v.object_path);
                        return Err("unlock cancelled".into());
                    }
                    refresh_from_bus(d, &conn);
                    let mp = find_volume_by_object(d, &v.object_path)
                        .and_then(|vol| vol.mount_point)
                        .unwrap_or_default();
                    verify_ro_if_required(&v.label, &mp, mount_ro)?;
                    mp
                }
                Err(e) => {
                    if cancel.load(Ordering::SeqCst) {
                        mark_cancelled_and_cleanup(d, &conn, &v.object_path);
                        return Err("unlock cancelled".into());
                    }
                    return Err(format!("unlocked, but mount failed: {e:#}"));
                }
            },
            None => String::new(),
        };

        if cancel.load(Ordering::SeqCst) {
            mark_cancelled_and_cleanup(d, &conn, &v.object_path);
            return Err("unlock cancelled".into());
        }

        {
            let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
            g.held_ids.remove(&v.id);
            g.held_ids.remove(&latest_id);
            let o = g.overlays.entry(latest_id.clone()).or_default();
            o.state = None;
            o.held_reason = None;
            o.error = None;
        }
        update(d, |y| {
            if y.unlock_prompt()
                .is_some_and(|p| p.volume_id == v.id || p.object_path == v.object_path)
            {
                y.set_unlock_prompt(None);
            }
        });
        refresh_from_bus(d, &conn);
        if cfg.notify && !mp.is_empty() {
            notify_actions(
                &latest_id,
                &format!("Unlocked {}", v.label),
                &mp,
                0,
                "drive-removable-media-usb",
                &[("open", "Open"), ("eject", "Eject")],
            );
        }
        Ok(if mp.is_empty() {
            format!("unlocked {}", v.label)
        } else {
            mp
        })
    })();

    {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        if g.active_unlocks
            .get(&v.id)
            .is_some_and(|u| u.token == token)
        {
            g.active_unlocks.remove(&v.id);
        }
    }
    if let Err(ref e) = res {
        if cancel.load(Ordering::SeqCst) {
            update(d, |y| {
                if y.unlock_prompt()
                    .is_some_and(|p| p.volume_id == v.id || p.object_path == v.object_path)
                {
                    y.set_unlock_prompt(None);
                }
            });
        } else if unlocked_for_mount {
            update(d, |y| {
                if y.unlock_prompt()
                    .is_some_and(|p| p.volume_id == v.id || p.object_path == v.object_path)
                {
                    y.set_unlock_prompt(None);
                }
            });
            set_error(d, &latest_id, Some(e.clone()));
        } else if !set_prompt_busy(false, Some(e.clone())) {
            set_error(d, &latest_id, Some(e.clone()));
        }
    }
    res
}

fn terminate_broker_group(child: &mut std::process::Child, pgid: u32) {
    if pgid > 1 {
        unsafe {
            libc::kill(-(pgid as libc::pid_t), libc::SIGTERM);
        }
    } else {
        let _ = child.kill();
    }
    let grace = Instant::now() + Duration::from_millis(500);
    while Instant::now() < grace {
        match child.try_wait() {
            Ok(Some(_)) => {
                // Ensure no helper subprocess remains alive in the group.
                if pgid > 1 {
                    unsafe {
                        libc::kill(-(pgid as libc::pid_t), libc::SIGKILL);
                    }
                }
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break,
        }
    }
    if pgid > 1 {
        unsafe {
            libc::kill(-(pgid as libc::pid_t), libc::SIGKILL);
        }
    } else {
        let _ = child.kill();
    }
    let _ = child.wait();
}

#[allow(clippy::too_many_arguments)]
fn unlock_via_broker(
    conn: &zbus::Connection,
    object_path: &str,
    label: &str,
    secret_name: &str,
    read_only: bool,
    token: u64,
    cancel: &AtomicBool,
    child_pid: &Mutex<Option<u32>>,
) -> Result<(), BrokerErr> {
    let exe =
        paths::exe().ok_or_else(|| BrokerErr::Failed("cannot locate coupler binary".into()))?;
    let started = StartedFlag(paths::runtime_dir().join(format!(
        "unlock-started-{}-{token}.flag",
        std::process::id()
    )));
    let _ = std::fs::remove_file(&started.0);

    let mut cmd = Command::new("broker");
    cmd.arg("exec")
        .arg(secret_name)
        .args(["--request", "--reason"])
        .arg(format!("Unlock removable volume {label}"))
        .arg("--")
        .arg(&exe)
        .arg("_unlock-from-env")
        .arg(secret_name)
        .arg(object_path)
        .arg("--started-file")
        .arg(&started.0);
    if read_only {
        cmd.arg("--read-only");
    }
    // Put broker and its helper child in a dedicated process group so cancel
    // and timeout can terminate both cleanly.
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| BrokerErr::Failed(format!("cannot run broker: {e}")))?;
    let pgid = child.id();
    *child_pid.lock().unwrap_or_else(|e| e.into_inner()) = Some(pgid);

    let deadline = Instant::now() + Duration::from_secs(115);
    let mut ticks: u32 = 0;
    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            // Only treat the unlock as external if our helper has not yet
            // signalled that it started calling Encrypted.Unlock. Checking the
            // bus before the flag closes the race where the helper creates the
            // flag and finishes unlocking in between.
            let already_unlocked =
                is_object_unlocked_on_bus(conn, object_path) && !started.0.exists();
            terminate_broker_group(&mut child, pgid);
            *child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err(BrokerErr::Cancelled { already_unlocked });
        }
        if Instant::now() >= deadline {
            let already_unlocked =
                is_object_unlocked_on_bus(conn, object_path) && !started.0.exists();
            terminate_broker_group(&mut child, pgid);
            *child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err(BrokerErr::TimedOut { already_unlocked });
        }
        // Release BusyGuard promptly if another tool unlocks the drive while
        // broker is still waiting for approval.
        if ticks > 0
            && ticks.is_multiple_of(5)
            && is_object_unlocked_on_bus(conn, object_path)
            && !started.0.exists()
        {
            terminate_broker_group(&mut child, pgid);
            *child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err(BrokerErr::ExternalUnlock);
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                ticks = ticks.wrapping_add(1);
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                *child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Err(BrokerErr::Failed(format!("broker wait failed: {e}")));
            }
        }
    };
    *child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if status.success() {
        Ok(())
    } else {
        let mut stderr = String::new();
        if let Some(mut err_pipe) = child.stderr.take() {
            use std::io::Read;
            let _ = err_pipe.read_to_string(&mut stderr);
        }
        let msg = stderr.trim();
        Err(BrokerErr::Failed(if msg.is_empty() {
            format!("broker unlock failed ({status})")
        } else {
            msg.to_string()
        }))
    }
}

/// Internal helper invoked by `broker exec`: reads the passphrase from the
/// named environment variable into a `SecretString`, unsets it from the env
/// table for any child processes, and calls `Encrypted.Unlock` on UDisks2.
pub fn unlock_from_env(
    secret_var: &str,
    object_path: &str,
    read_only: bool,
    started_file: Option<&str>,
) -> anyhow::Result<()> {
    if !coupler_core::drives::is_valid_broker_secret(secret_var) {
        anyhow::bail!("invalid secret env var name `{secret_var}`");
    }
    let raw = std::env::var(secret_var)
        .map_err(|_| anyhow::anyhow!("secret env var `{secret_var}` is missing"))?;
    let secret = SecretString::new(raw);
    unsafe {
        std::env::remove_var(secret_var);
    }
    if secret.is_empty() {
        anyhow::bail!("secret `{secret_var}` is empty");
    }
    let conn = system_conn()?;
    if let Some(path) = started_file {
        use anyhow::Context;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("cannot write unlock marker {path}"))?;
    }
    dbus::udisks_unlock(&conn, object_path, secret.as_str(), read_only)?;
    Ok(())
}

pub fn ignore_held(d: &Shared, query: &str) -> Result<(), String> {
    let v = find_volume(d, query)?;
    {
        let mut g = rt().lock().unwrap_or_else(|e| e.into_inner());
        g.held_ids.remove(&v.id);
        let o = g.overlays.entry(v.id.clone()).or_default();
        o.ignored_while_locked = true;
        o.state = None;
        o.held_reason = None;
    }
    let cfg = d.lock().yard.config().drives.clone();
    rebuild_and_publish(d, &cfg);
    Ok(())
}

pub fn close_blocker(d: &Shared, query: &str, pid: u32, force: bool) -> Result<String, String> {
    let v = find_volume(d, query)?;
    let Some(mp) = v.mount_point else {
        return Err(format!("{} is no longer mounted", v.label));
    };
    crate::handles::close_verified_blocker(&mp, pid, force)?;
    std::thread::sleep(Duration::from_millis(250));
    let remaining = refresh_handles(d, &v.id)?;
    Ok(if remaining.is_empty() {
        "cleared; ready to eject".into()
    } else {
        format!("{} handle(s) remain", remaining.len())
    })
}

fn open_path(d: &Shared, mount_point: &str) {
    let argv = d.lock().yard.config().drives.open_command.clone();
    let Some((prog, rest)) = argv.split_first() else {
        return;
    };
    if let Ok(mut child) = Command::new(prog)
        .args(rest)
        .arg(mount_point)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn handle_toast_action(d: &Shared, notif_id: u32, action: String) {
    let vid = {
        let g = rt().lock().unwrap_or_else(|e| e.into_inner());
        g.notif_targets.get(&notif_id).cloned()
    };
    let Some(vid) = vid else {
        return;
    };
    let d2 = d.clone();
    std::thread::spawn(move || match action.as_str() {
        "open" => {
            if let Ok(v) = find_volume(&d2, &vid)
                && let Some(mp) = v.mount_point
            {
                open_path(&d2, &mp);
            }
        }
        "eject" => {
            let _ = eject(&d2, Some(&vid), false, false);
        }
        "mount" => {
            let _ = mount(&d2, &vid, false);
        }
        "mount_ro" => {
            let _ = mount(&d2, &vid, true);
        }
        "ignore" => {
            let _ = ignore_held(&d2, &vid);
        }
        "unlock" => {
            let _ = prompt_unlock(&d2, &vid);
            crate::daemon::open_tab(&d2, "drives");
        }
        _ => {}
    });
}

/// A UDisks2 job starting, progressing or ending. What it did to a drive is
/// announced on the drive itself.
fn is_job(msg: &zbus::Message) -> bool {
    const JOBS: &str = "/org/freedesktop/UDisks2/jobs/";
    let header = msg.header();
    if header.path().is_some_and(|p| p.as_str().starts_with(JOBS)) {
        return true;
    }
    let object = match header.member().map(|m| m.as_str()) {
        Some("InterfacesAdded") => dbus::interfaces_added(msg).map(|(p, _)| p),
        Some("InterfacesRemoved") => dbus::interfaces_removed(msg).map(|(p, _)| p),
        _ => None,
    };
    object.is_some_and(|p| p.starts_with(JOBS))
}

/// Long-running UDisks2 + login1 watcher thread spawned by `daemon::run()`.
pub fn run(d: Shared) {
    let d_toast = d.clone();
    crate::alerts::spawn_action_listener(move |nid, key| {
        handle_toast_action(&d_toast, nid, key);
    });

    loop {
        let res = (|| -> anyhow::Result<()> {
            let conn = system_conn()?;
            let session = session_path(&conn);
            let mut subscribed = session.clone().unwrap_or_default();
            let rules = dbus::udisks_rules(subscribed.as_deref())?;
            let mut streams = dbus::subscribe_all(&conn, rules)?;
            rescan(&d, &conn, session);
            let mut cursor = 0usize;
            while let Some(msg) = dbus::next_signal(&mut streams, &mut cursor) {
                if is_job(&msg) {
                    continue;
                }
                // Plugging in a drive announces a dozen things at once: let
                // them land, then read UDisks2 once for all of them.
                std::thread::sleep(Duration::from_millis(50));
                dbus::drain(&mut streams);
                let session = session_path(&conn);
                if let Ok(now) = &session
                    && *now != subscribed
                {
                    streams = dbus::subscribe_all(&conn, dbus::udisks_rules(now.as_deref())?)?;
                    subscribed = now.clone();
                    cursor = 0;
                }
                rescan(&d, &conn, session);
            }
            Ok(())
        })();
        if let Err(e) = res {
            eprintln!("coupler: udisks2 watcher: {e:#}");
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountinfo_ro_checks_mount_and_superblock_options() {
        let rw = "42 1 8:17 / /media/USB rw,nosuid - ext4 /dev/sdb1 rw,errors=remount-ro";
        assert_eq!(
            parse_mountinfo_ro_line(rw),
            Some(("/media/USB".into(), false))
        );
        let mount_ro = "42 1 8:17 / /media/USB ro,nosuid - ext4 /dev/sdb1 rw";
        assert_eq!(
            parse_mountinfo_ro_line(mount_ro),
            Some(("/media/USB".into(), true))
        );
        let sb_ro = "42 1 8:17 / /media/My\\040USB rw,nosuid - ext4 /dev/sdb1 ro,errors=remount-ro";
        assert_eq!(
            parse_mountinfo_ro_line(sb_ro),
            Some(("/media/My USB".into(), true))
        );
    }

    #[test]
    fn a_second_mount_of_the_same_drive_is_found() {
        let info = "\
42 1 8:17 / /media/USB rw - ext4 /dev/sdb1 rw
43 1 8:17 /photos /srv/my\\040photos rw - ext4 /dev/sdb1 rw
44 1 0:51 /@home /mnt/home rw - btrfs /dev/sdc1 rw
45 1 8:2 / / rw - ext4 /dev/sda2 rw
";
        assert_eq!(
            mounts_of(info, (8, 17), &["/dev/sdb1"]),
            ["/media/USB", "/srv/my photos"]
        );
        assert_eq!(mounts_of(info, (8, 33), &["/dev/sdc1"]), ["/mnt/home"]);
        assert!(mounts_of(info, (8, 49), &["/dev/sdd1"]).is_empty());
    }

    #[test]
    fn busy_guard_wait_serializes_same_drive() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let key = "test-busy-wait-drive".to_string();
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let g1 = BusyGuard::acquire_wait(key.clone(), Duration::from_secs(2)).unwrap();
        active.fetch_add(1, Ordering::SeqCst);
        max_active.store(1, Ordering::SeqCst);

        let key2 = key.clone();
        let a2 = active.clone();
        let m2 = max_active.clone();
        let t = std::thread::spawn(move || {
            let _g2 = BusyGuard::acquire_wait(key2, Duration::from_secs(2)).unwrap();
            let now = a2.fetch_add(1, Ordering::SeqCst) + 1;
            m2.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            a2.fetch_sub(1, Ordering::SeqCst);
        });

        std::thread::sleep(Duration::from_millis(40));
        active.fetch_sub(1, Ordering::SeqCst);
        drop(g1);
        t.join().unwrap();
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
    }
}
