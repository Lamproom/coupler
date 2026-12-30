//! Android phone reachability, non-destructive `adb` port-5037 guard,
//! `scrcpy` launcher, and lease reaper thread.

use crate::daemon::{Shared, update};
use coupler_core::config::{Config, PhonesConfig};
use coupler_core::now_ms;
use coupler_core::paths;
use coupler_core::phones::{
    ADB_PORT, AdbMismatch, DeviceProbe, PROBE_DELIM, Phone, PhoneLease, PhoneState, PhonesState,
    merge_phones, parse_adb_devices, parse_device_probe, parse_mdns_services,
    parse_proc_tcp_listen_inodes, pick_phone,
};
use coupler_core::protocol::Session;
use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

const ADB_LIST_TIMEOUT: Duration = Duration::from_secs(3);
const ADB_MDNS_TIMEOUT: Duration = Duration::from_secs(2);
const ADB_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const ADB_RESTART_TIMEOUT: Duration = Duration::from_secs(5);

pub enum Cmd {
    Config(Box<Config>),
    Refresh(Option<mpsc::Sender<Result<(), String>>>),
    RestartAdb(mpsc::Sender<Result<String, String>>),
}

/// What owns TCP port 5037 right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Port5037Owner {
    Free,
    Adb(PathBuf),
    NonAdb(PathBuf),
    Unknown,
}

fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        paths::home().join(rest)
    } else if trimmed == "~" {
        paths::home()
    } else {
        PathBuf::from(trimmed)
    }
}

fn is_executable_file(p: &Path) -> bool {
    std::fs::metadata(p)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Resolves the preferred `adb` binary, strongly favoring the Android SDK
/// build over Arch's `/usr/bin/adb`.
pub fn resolve_adb(cfg: &PhonesConfig) -> Option<PathBuf> {
    if let Some(explicit) = cfg.adb.as_deref().filter(|s| !s.trim().is_empty()) {
        let p = expand_tilde(explicit);
        if is_executable_file(&p) {
            return Some(p);
        }
        if !explicit.contains('/')
            && let Some(found) = find_on_path(explicit.trim())
        {
            return Some(found);
        }
    }
    for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(sdk) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let p = PathBuf::from(sdk).join("platform-tools/adb");
            if is_executable_file(&p) {
                return Some(p);
            }
        }
    }
    let home_sdk = paths::home().join("Android/Sdk/platform-tools/adb");
    if is_executable_file(&home_sdk) {
        return Some(home_sdk);
    }
    find_on_path("adb")
}

/// Resolves the `scrcpy` binary if installed.
pub fn resolve_scrcpy(cfg: &PhonesConfig) -> Option<PathBuf> {
    if let Some(explicit) = cfg.scrcpy.as_deref().filter(|s| !s.trim().is_empty()) {
        let p = expand_tilde(explicit);
        if is_executable_file(&p) {
            return Some(p);
        }
        if !explicit.contains('/') {
            return find_on_path(explicit.trim());
        }
        return None;
    }
    find_on_path("scrcpy")
}

/// Classifies whatever owns TCP port 5037 without ever trusting non-`adb`
/// binaries or confusing an unreadable root/container socket with a free port.
pub fn port_5037_owner() -> Port5037Owner {
    let mut inodes = HashSet::new();
    for file in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(text) = std::fs::read_to_string(file) {
            for ino in parse_proc_tcp_listen_inodes(&text, ADB_PORT) {
                inodes.insert(format!("socket:[{ino}]"));
            }
        }
    }
    if inodes.is_empty() {
        return Port5037Owner::Free;
    }
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        return Port5037Owner::Unknown;
    };
    for entry in proc_dir.flatten() {
        let name = entry.file_name();
        let pid_str = name.to_string_lossy();
        if !pid_str.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            if inodes.contains(&target.to_string_lossy().into_owned()) {
                let Ok(exe) = std::fs::read_link(entry.path().join("exe")) else {
                    return Port5037Owner::Unknown;
                };
                let s = exe.to_string_lossy();
                let cleaned = s.strip_suffix(" (deleted)").unwrap_or(&s);
                let path = PathBuf::from(cleaned);
                if path.file_name().is_some_and(|n| n == "adb") {
                    return Port5037Owner::Adb(path);
                }
                return Port5037Owner::NonAdb(path);
            }
        }
    }
    Port5037Owner::Unknown
}

/// Reads field 22 (`starttime`) from `/proc/<pid>/stat` when `pid` is alive
/// (not a zombie or dead task).
pub fn pid_start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let pos = stat.rfind(')')?;
    let mut fields = stat[pos + 1..].split_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    // After state (field 3), starttime (field 22) is index 18 (0-based).
    fields.nth(18)?.parse::<u64>().ok()
}

/// True when `pid` is alive and (if `expected_start` is known) has the same
/// `/proc/<pid>/stat` start time to guard against PID reuse.
pub fn pid_is_alive(pid: u32, expected_start: Option<u64>) -> bool {
    let Some(actual) = pid_start_ticks(pid) else {
        return false;
    };
    expected_start.is_none_or(|want| want == actual)
}

fn same_binary(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

/// Starts `adb` inside its own transient user scope so `coupler.service`
/// restarts (`KillMode=control-group`) never kill the adb daemon.
fn start_adb_server(adb: &Path) -> Result<(), String> {
    let adb_s = adb.display().to_string();
    let scoped_argv = vec![
        "systemd-run".to_string(),
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        "--collect".into(),
        "--slice=app.slice".into(),
        "--".into(),
        adb_s.clone(),
        "-P".into(),
        ADB_PORT.to_string(),
        "start-server".into(),
    ];
    match crate::calls::output(&scoped_argv, ADB_RESTART_TIMEOUT) {
        Ok(_) => Ok(()),
        Err(e) if !coupler_core::paths::on_path("systemd-run") => {
            let direct_argv = vec![
                adb_s,
                "-P".into(),
                ADB_PORT.to_string(),
                "start-server".into(),
            ];
            crate::calls::output(&direct_argv, ADB_RESTART_TIMEOUT)
                .map(|_| ())
                .map_err(|e2| format!("{e2} (systemd-run unavailable: {e})"))
        }
        Err(e) => Err(e),
    }
}

fn probe_script() -> String {
    format!(
        "getprop ro.product.model; echo {d}; \
         getprop ro.build.version.release; echo {d}; \
         getprop ro.build.version.sdk; echo {d}; \
         getprop ro.serialno; echo {d}; \
         dumpsys battery; echo {d}; \
         dumpsys power | grep -E 'mWakefulness=|Display Power:' || true; echo {d}; \
         dumpsys window policy | grep -E 'showing=|screenState=|isStatusBarKeyguard|mInputRestricted' || true",
        d = PROBE_DELIM
    )
}

fn probe(
    cfg: &Config,
    prev: &[Phone],
    leases: &BTreeMap<String, PhoneLease>,
    known_serials: &mut BTreeMap<String, String>,
    system_enabled: bool,
) -> PhonesState {
    let adb_path = resolve_adb(&cfg.phones);
    let scrcpy_available = resolve_scrcpy(&cfg.phones).is_some();
    let now = now_ms();

    let adb_str = adb_path.as_ref().map(|p| p.display().to_string());
    if !cfg.phones.enabled {
        return PhonesState {
            enabled: false,
            adb_path: adb_str,
            scrcpy_available,
            ..Default::default()
        };
    }

    if !system_enabled {
        let mut ignored = BTreeMap::new();
        let phones = merge_phones(
            &cfg.phone,
            &[],
            &[],
            &BTreeMap::new(),
            leases,
            prev,
            &mut ignored,
            now,
        );
        return PhonesState {
            enabled: true,
            adb_path: adb_str,
            scrcpy_available,
            phones,
            ..Default::default()
        };
    }

    let Some(expected_adb) = adb_path else {
        let mut ignored = BTreeMap::new();
        let phones = merge_phones(
            &cfg.phone,
            &[],
            &[],
            &BTreeMap::new(),
            leases,
            prev,
            &mut ignored,
            now,
        );
        return PhonesState {
            enabled: true,
            adb_path: None,
            scrcpy_available,
            phones,
            error: Some("adb is not installed".into()),
            ..Default::default()
        };
    };

    let owner = port_5037_owner();
    let (query_adb, server_str, adb_mismatch) = match &owner {
        Port5037Owner::NonAdb(p) => {
            let mut ignored = BTreeMap::new();
            let phones = merge_phones(
                &cfg.phone,
                &[],
                &[],
                &BTreeMap::new(),
                leases,
                prev,
                &mut ignored,
                now,
            );
            return PhonesState {
                enabled: true,
                adb_path: Some(expected_adb.display().to_string()),
                server_exe: None,
                adb_mismatch: None,
                scrcpy_available,
                phones,
                error: Some(format!("port 5037 is owned by {} (not adb)", p.display())),
            };
        }
        Port5037Owner::Unknown => {
            let mut ignored = BTreeMap::new();
            let phones = merge_phones(
                &cfg.phone,
                &[],
                &[],
                &BTreeMap::new(),
                leases,
                prev,
                &mut ignored,
                now,
            );
            return PhonesState {
                enabled: true,
                adb_path: Some(expected_adb.display().to_string()),
                server_exe: None,
                adb_mismatch: None,
                scrcpy_available,
                phones,
                error: Some(
                    "port 5037 is in use by another user or container; not querying adb".into(),
                ),
            };
        }
        Port5037Owner::Free => {
            let should_start = cfg.phones.start_server.unwrap_or(!cfg.phone.is_empty());
            if !should_start {
                let mut ignored = BTreeMap::new();
                let phones = merge_phones(
                    &cfg.phone,
                    &[],
                    &[],
                    &BTreeMap::new(),
                    leases,
                    prev,
                    &mut ignored,
                    now,
                );
                return PhonesState {
                    enabled: true,
                    adb_path: Some(expected_adb.display().to_string()),
                    server_exe: None,
                    adb_mismatch: None,
                    scrcpy_available,
                    phones,
                    error: None,
                };
            }
            if let Err(e) = start_adb_server(&expected_adb) {
                let mut ignored = BTreeMap::new();
                let phones = merge_phones(
                    &cfg.phone,
                    &[],
                    &[],
                    &BTreeMap::new(),
                    leases,
                    prev,
                    &mut ignored,
                    now,
                );
                return PhonesState {
                    enabled: true,
                    adb_path: Some(expected_adb.display().to_string()),
                    server_exe: None,
                    adb_mismatch: None,
                    scrcpy_available,
                    phones,
                    error: Some(format!("failed to start adb server: {e}")),
                };
            }
            (
                expected_adb.clone(),
                Some(expected_adb.display().to_string()),
                None,
            )
        }
        Port5037Owner::Adb(running) if !same_binary(running, &expected_adb) => (
            running.clone(),
            Some(running.display().to_string()),
            Some(AdbMismatch {
                running: running.display().to_string(),
                expected: expected_adb.display().to_string(),
            }),
        ),
        Port5037Owner::Adb(running) => (
            expected_adb.clone(),
            Some(running.display().to_string()),
            None,
        ),
    };

    let devices_argv = vec![
        query_adb.display().to_string(),
        "devices".into(),
        "-l".into(),
    ];
    let raw = match crate::calls::output(&devices_argv, ADB_LIST_TIMEOUT) {
        Ok(out) => parse_adb_devices(&out),
        Err(e) => {
            let mut ignored = BTreeMap::new();
            let phones = merge_phones(
                &cfg.phone,
                &[],
                &[],
                &BTreeMap::new(),
                leases,
                prev,
                &mut ignored,
                now,
            );
            return PhonesState {
                enabled: true,
                adb_path: Some(expected_adb.display().to_string()),
                server_exe: server_str,
                adb_mismatch,
                scrcpy_available,
                phones,
                error: Some(format!("adb devices failed: {e}")),
            };
        }
    };

    let mdns_argv = vec![
        query_adb.display().to_string(),
        "mdns".into(),
        "services".into(),
    ];
    let mdns = crate::calls::output(&mdns_argv, ADB_MDNS_TIMEOUT)
        .map(|out| parse_mdns_services(&out))
        .unwrap_or_default();

    let script = probe_script();
    let ready_serials: Vec<&str> = raw
        .iter()
        .filter(|d| d.state == PhoneState::Ready)
        .map(|d| d.serial.as_str())
        .collect();
    let mut probes = BTreeMap::<String, DeviceProbe>::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = ready_serials
            .iter()
            .map(|&serial| {
                let adb = &query_adb;
                let scr = &script;
                scope.spawn(move || {
                    let argv = vec![
                        adb.display().to_string(),
                        "-s".into(),
                        serial.to_string(),
                        "shell".into(),
                        scr.clone(),
                    ];
                    crate::calls::output(&argv, ADB_PROBE_TIMEOUT)
                        .ok()
                        .map(|out| (serial.to_string(), parse_device_probe(&out)))
                })
            })
            .collect();
        for h in handles {
            if let Ok(Some((serial, p))) = h.join() {
                probes.insert(serial, p);
            }
        }
    });

    let server_after = match port_5037_owner() {
        Port5037Owner::Adb(p) => Some(p.display().to_string()),
        Port5037Owner::NonAdb(_) | Port5037Owner::Unknown => None,
        Port5037Owner::Free => server_str,
    };
    let phones = merge_phones(
        &cfg.phone,
        &raw,
        &mdns,
        &probes,
        leases,
        prev,
        known_serials,
        now,
    );
    PhonesState {
        enabled: true,
        adb_path: Some(expected_adb.display().to_string()),
        server_exe: server_after,
        adb_mismatch,
        scrcpy_available,
        phones,
        error: None,
    }
}

/// Restarts port 5037 using the preferred SDK `adb` binary inside its own
/// transient scope (refusing to touch non-adb or unreadable port owners).
/// Returns `(result, touched)` where `touched` is true once `kill-server` or
/// `start-server` was invoked.
fn restart_adb_tracked(cfg: &Config) -> (Result<String, String>, bool) {
    let Some(expected) = resolve_adb(&cfg.phones) else {
        return (Err("adb is not installed".into()), false);
    };
    match port_5037_owner() {
        Port5037Owner::NonAdb(p) => {
            return (
                Err(format!(
                    "port 5037 is owned by {} (not adb); stop it first",
                    p.display()
                )),
                false,
            );
        }
        Port5037Owner::Unknown => {
            return (
                Err(
                    "port 5037 is in use by another user or container; cannot restart adb safely"
                        .into(),
                ),
                false,
            );
        }
        Port5037Owner::Adb(running) => {
            let _ = crate::calls::output(
                &[running.display().to_string(), "kill-server".into()],
                ADB_LIST_TIMEOUT,
            );
        }
        Port5037Owner::Free => {}
    }
    if let Err(e) = start_adb_server(&expected) {
        return (
            Err(format!("failed to start {}: {e}", expected.display())),
            true,
        );
    }
    let res = match port_5037_owner() {
        Port5037Owner::Adb(running) if same_binary(&running, &expected) => {
            Ok(format!("started adb server from {}", expected.display()))
        }
        Port5037Owner::Adb(running) => Err(format!(
            "port 5037 is still owned by {} (expected {})",
            running.display(),
            expected.display()
        )),
        Port5037Owner::NonAdb(p) => Err(format!("port 5037 is owned by {} (not adb)", p.display())),
        Port5037Owner::Unknown => {
            Err("port 5037 is in use by another user or container after restart".into())
        }
        Port5037Owner::Free => Err(format!(
            "adb server from {} did not bind port 5037",
            expected.display()
        )),
    };
    (res, true)
}

#[cfg(test)]
#[allow(dead_code)]
pub fn restart_adb(cfg: &Config) -> Result<String, String> {
    restart_adb_tracked(cfg).0
}

fn check_early_exit(child: &mut std::process::Child) -> Result<bool, String> {
    for _ in 0..4 {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(true),
            Ok(Some(status)) => return Err(format!("exited with {status}")),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(false)
}

/// Launches `scrcpy` for a reachable phone using the active/preferred `adb`
/// binary via `ADB` so `scrcpy` never replaces the server on port 5037.
pub fn mirror(
    d: &Shared,
    target: Option<&str>,
    session: Option<Session>,
) -> Result<String, String> {
    let (cfg, phones_state, fallback_session) = {
        let st = d.lock();
        (
            st.yard.config().clone(),
            st.yard.phones().clone(),
            st.session(),
        )
    };
    let scrcpy = resolve_scrcpy(&cfg.phones).ok_or("scrcpy is not installed")?;
    let phone = match target.map(str::trim).filter(|s| !s.is_empty()) {
        Some(q) => pick_phone(&phones_state.phones, q)?.clone(),
        None => {
            let ready: Vec<&Phone> = phones_state.phones.iter().filter(|p| p.reachable).collect();
            match ready.as_slice() {
                [one] => (*one).clone(),
                [] => return Err("no reachable Android phone found".into()),
                many => {
                    let names: Vec<&str> = many.iter().map(|p| p.name.as_str()).collect();
                    return Err(format!(
                        "several phones are reachable ({}); name one",
                        names.join(", ")
                    ));
                }
            }
        }
    };
    if !phone.reachable {
        let hint = phone
            .action_needed
            .as_deref()
            .unwrap_or("phone is not ready");
        return Err(format!(
            "{} is {} ({hint})",
            phone.name,
            phone.state.as_str()
        ));
    }
    let adb_env = match port_5037_owner() {
        Port5037Owner::Adb(p) => Some(p.into_os_string()),
        Port5037Owner::Free => resolve_adb(&cfg.phones).map(|p| p.into_os_string()),
        Port5037Owner::NonAdb(p) => {
            return Err(format!("port 5037 is owned by {} (not adb)", p.display()));
        }
        Port5037Owner::Unknown => {
            return Err("port 5037 is in use by another user or container".into());
        }
    };
    let title = format!("Coupler - {}", phone.name);
    let mut scrcpy_args = vec![
        "-s".to_string(),
        phone.serial.clone(),
        "--window-title".into(),
        title,
    ];
    scrcpy_args.extend(cfg.phones.scrcpy_args.iter().cloned());

    let apply_env = |cmd: &mut std::process::Command| {
        if let Some(ref adb) = adb_env {
            cmd.env("ADB", adb);
        }
        let sess = session.as_ref().or(fallback_session.as_ref());
        for (var, val) in sess.map(Session::vars).into_iter().flatten() {
            match val {
                Some(v) => cmd.env(var, v),
                None => cmd.env_remove(var),
            };
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
    };

    let mut scoped = std::process::Command::new("systemd-run");
    scoped
        .args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--slice=app.slice",
            "--",
        ])
        .arg(&scrcpy)
        .args(&scrcpy_args);
    apply_env(&mut scoped);

    let child_res = match scoped.spawn() {
        Ok(mut child) => match check_early_exit(&mut child) {
            Ok(true) => return Ok(format!("mirroring {}", phone.name)),
            Ok(false) => Ok(child),
            Err(scope_err) => {
                let mut direct = std::process::Command::new(&scrcpy);
                direct.args(&scrcpy_args);
                apply_env(&mut direct);
                match direct.spawn() {
                    Ok(mut dchild) => match check_early_exit(&mut dchild) {
                        Ok(true) => return Ok(format!("mirroring {}", phone.name)),
                        Ok(false) => Ok(dchild),
                        Err(e) => Err(format!("scrcpy failed: {e} (scope: {scope_err})")),
                    },
                    Err(e) => Err(format!("scrcpy failed: {e} (scope: {scope_err})")),
                }
            }
        },
        Err(_) => {
            let mut direct = std::process::Command::new(&scrcpy);
            direct.args(&scrcpy_args);
            apply_env(&mut direct);
            match direct.spawn() {
                Ok(mut dchild) => match check_early_exit(&mut dchild) {
                    Ok(true) => return Ok(format!("mirroring {}", phone.name)),
                    Ok(false) => Ok(dchild),
                    Err(e) => Err(format!("scrcpy failed: {e}")),
                },
                Err(e) => Err(format!("cannot start scrcpy: {e}")),
            }
        }
    };
    let mut child = child_res?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(format!("mirroring {}", phone.name))
}

fn do_refresh(
    d: &Shared,
    cfg: &Config,
    known_serials: &mut BTreeMap<String, String>,
    system_enabled: bool,
) {
    let (prev, leases) = {
        let mut st = d.lock();
        let now = now_ms();
        st.yard.reap_phone_leases(now, pid_is_alive);
        (
            st.yard.phones().phones.clone(),
            st.yard.phone_leases().clone(),
        )
    };
    let next = probe(cfg, &prev, &leases, known_serials, system_enabled);
    update(d, |y| {
        y.reap_phone_leases(now_ms(), pid_is_alive);
        y.set_phones(next);
    });
}

pub fn run(d: Shared, rx: mpsc::Receiver<Cmd>) {
    let system_enabled =
        std::env::var_os("COUPLER_NO_SYSTEM").is_none_or(|v| v.is_empty() || v == "0");
    let mut cfg = d.lock().yard.config().clone();
    let mut known_serials = BTreeMap::new();
    let mut pending: Option<Cmd> = None;
    do_refresh(&d, &cfg, &mut known_serials, system_enabled);

    loop {
        let next_cmd = match pending.take() {
            Some(cmd) => Ok(cmd),
            None => {
                let wait = Duration::from_secs(cfg.phones.poll_seconds.max(1) as u64);
                rx.recv_timeout(wait)
            }
        };
        match next_cmd {
            Ok(Cmd::Config(next_cfg)) => {
                cfg = *next_cfg;
                do_refresh(&d, &cfg, &mut known_serials, system_enabled);
            }
            Ok(Cmd::Refresh(reply)) => {
                let mut waiters = Vec::new();
                if let Some(tx) = reply {
                    waiters.push(tx);
                }
                loop {
                    match rx.try_recv() {
                        Ok(Cmd::Refresh(tx)) => {
                            if let Some(tx) = tx {
                                waiters.push(tx);
                            }
                        }
                        Ok(other) => {
                            pending = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                do_refresh(&d, &cfg, &mut known_serials, system_enabled);
                for tx in waiters {
                    let _ = tx.send(Ok(()));
                }
            }
            Ok(Cmd::RestartAdb(reply)) => {
                let (res, touched) = if !system_enabled {
                    (Err("adb control disabled in isolated mode".into()), false)
                } else {
                    restart_adb_tracked(&cfg)
                };
                let _ = reply.send(res);
                if touched {
                    // Refresh after answering so callers never time out waiting
                    // for per-device shell probes, even if post-restart verification
                    // returned an error (for example with a wrapper script).
                    do_refresh(&d, &cfg, &mut known_serials, system_enabled);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                do_refresh(&d, &cfg, &mut known_serials, system_enabled);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}
