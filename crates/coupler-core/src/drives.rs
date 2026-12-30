//! Pure removable-drive modeling, UDisks2 property parsing, LUKS backing
//! merge, mount-prefix attribution matching, and honest flush-progress math.
//! All D-Bus, `/proc`, and `syncfs` I/O lives in the `coupler` daemon crate.

use crate::config::DrivesConfig;
use crate::sources::{Props, Value, clean};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{HashMap, HashSet};
use std::fmt;

/// State of a removable volume in the drawer, bar lamp, and CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum VolumeState {
    Mounted,
    #[default]
    Unmounted,
    Locked,
    HeldWhileLocked,
    Flushing,
    EjectBlocked,
    Error,
}

impl VolumeState {
    pub fn as_str(self) -> &'static str {
        match self {
            VolumeState::Mounted => "mounted",
            VolumeState::Unmounted => "unmounted",
            VolumeState::Locked => "locked",
            VolumeState::HeldWhileLocked => "held-while-locked",
            VolumeState::Flushing => "flushing",
            VolumeState::EjectBlocked => "eject-blocked",
            VolumeState::Error => "error",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VolumeState::Mounted => "mounted",
            VolumeState::Unmounted => "unmounted",
            VolumeState::Locked => "locked",
            VolumeState::HeldWhileLocked => "held (locked)",
            VolumeState::Flushing => "flushing",
            VolumeState::EjectBlocked => "busy",
            VolumeState::Error => "error",
        }
    }
}

/// How a process holds a mount point open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum HandleKind {
    Cwd,
    Root,
    #[default]
    FdRead,
    FdWrite,
    Mmap,
}

impl HandleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            HandleKind::Cwd => "cwd",
            HandleKind::Root => "root",
            HandleKind::FdRead => "fd-read",
            HandleKind::FdWrite => "fd-write",
            HandleKind::Mmap => "mmap",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            HandleKind::Cwd => "cwd",
            HandleKind::Root => "root",
            HandleKind::FdRead => "read",
            HandleKind::FdWrite => "write",
            HandleKind::Mmap => "mmap",
        }
    }

    pub fn is_write(self) -> bool {
        matches!(self, HandleKind::FdWrite)
    }
}

/// One process holding an open file descriptor, mapping, cwd, or root under a
/// removable mount point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct OpenHandle {
    pub pid: u32,
    pub comm: String,
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub kind: HandleKind,
    pub path: String,
    #[serde(default)]
    pub write_count: usize,
    #[serde(default)]
    pub fd_count: usize,
}

/// Honest progress reported while `syncfs` flushes writes for an eject.
/// Linux does not expose per-BDI dirty counts to unprivileged users, so
/// `baseline_dirty_bytes`, `remaining_bytes`, and `percent` stay `None`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FlushProgress {
    pub started_ms: u64,
    pub bytes_flushed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_dirty_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    pub rate_bps: f64,
    pub inflight_ios: u64,
}

/// One removable volume (a filesystem partition, unencrypted stick, SD card,
/// or an encrypted container with its unlocked cleartext folded in).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Volume {
    pub id: String,
    /// Stable UDisks2 object path (for LUKS, the backing crypto block path).
    pub object_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub drive_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sibling_id: String,
    /// When an encrypted container is unlocked, the cleartext block object path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleartext_object: Option<String>,
    /// Active device node (`/dev/sda1` or `/dev/mapper/luks-...`).
    pub device: String,
    /// Backing encrypted block node when unlocked (`/dev/sda1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_device: Option<String>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_label: Option<String>,
    #[serde(default)]
    pub connection_bus: String,
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub serial: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_point: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default)]
    pub unlocked: bool,
    #[serde(default)]
    pub removable: bool,
    #[serde(default)]
    pub ejectable: bool,
    #[serde(default)]
    pub can_power_off: bool,
    #[serde(default)]
    pub state: VolumeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<OpenHandle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flush: Option<FlushProgress>,
    #[serde(default)]
    pub ignored_while_locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_reason: Option<String>,
    #[serde(default)]
    pub rule_matched: bool,
    #[serde(default)]
    pub rule_read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_auto_mount: Option<bool>,
    #[serde(default)]
    pub rule_open_on_mount: bool,
    #[serde(default)]
    pub since_ms: u64,
}

impl Volume {
    pub fn is_mounted(&self) -> bool {
        self.mount_point.as_deref().is_some_and(|m| !m.is_empty())
    }

    pub fn is_flushing(&self) -> bool {
        self.state == VolumeState::Flushing
    }

    pub fn is_blocked(&self) -> bool {
        self.state == VolumeState::EjectBlocked
    }

    /// Physical drive key used to serialize concurrent ops on sibling
    /// partitions and multi-slot card readers sharing a `SiblingId`.
    pub fn drive_key(&self) -> &str {
        if !self.sibling_id.is_empty() {
            self.sibling_id.as_str()
        } else if !self.drive_path.is_empty() {
            self.drive_path.as_str()
        } else {
            self.id.as_str()
        }
    }

    /// Object path to target for `Filesystem.Mount` / `Unmount`.
    pub fn fs_object_path(&self) -> &str {
        self.cleartext_object
            .as_deref()
            .unwrap_or(self.object_path.as_str())
    }

    /// Public shape for `coupler volumes --json` and `coupler watch --kind volume`.
    pub fn public(&self) -> PublicVolume {
        PublicVolume {
            id: self.id.clone(),
            label: self.label.clone(),
            device: self.device.clone(),
            uuid: self.uuid.clone(),
            fs_type: self.fs_type.clone(),
            mount_point: self.mount_point.clone(),
            size_bytes: self.size_bytes,
            used_bytes: self.used_bytes,
            read_only: self.read_only,
            encrypted: self.encrypted,
            unlocked: self.unlocked,
            state: self.state,
            blocker_count: self.blockers.len(),
            removed: false,
        }
    }

    /// Extracts `(disk, Option<part>)` for `/sys/block/<disk>[/<part>]` lookup.
    /// Prefers `backing_device` so unlocked LUKS volumes track real block I/O.
    pub fn sysfs_block_name(&self) -> Option<(String, Option<String>)> {
        let dev = self.backing_device.as_deref().unwrap_or(&self.device);
        sysfs_block_name_for(dev)
    }
}

/// Extracts `(disk, Option<part>)` from a `/dev/...` device node path.
pub fn sysfs_block_name_for(dev: &str) -> Option<(String, Option<String>)> {
    let name = dev.strip_prefix("/dev/")?;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    if name.starts_with("dm-") {
        return Some((name.to_string(), None));
    }
    if (name.starts_with("mmcblk") || name.starts_with("nvme"))
        && let Some(idx) = name.rfind('p')
        && idx > 0
        && name[idx + 1..].chars().all(|c| c.is_ascii_digit())
        && !name[idx + 1..].is_empty()
    {
        return Some((name[..idx].to_string(), Some(name.to_string())));
    }
    let digit_start = name.find(|c: char| c.is_ascii_digit());
    if let Some(idx) = digit_start
        && idx > 0
        && name[idx..].chars().all(|c| c.is_ascii_digit())
    {
        return Some((name[..idx].to_string(), Some(name.to_string())));
    }
    Some((name.to_string(), None))
}

/// Public JSON shape for removable volumes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublicVolume {
    pub id: String,
    pub label: String,
    pub device: String,
    pub uuid: Option<String>,
    pub fs_type: Option<String>,
    pub mount_point: Option<String>,
    pub size_bytes: u64,
    pub used_bytes: Option<u64>,
    pub read_only: bool,
    pub encrypted: bool,
    pub unlocked: bool,
    pub state: VolumeState,
    pub blocker_count: usize,
    /// True on `watch --kind volume` events emitted when a volume is unplugged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// Active LUKS unlock prompt shown in the drawer overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UnlockPrompt {
    pub volume_id: String,
    pub object_path: String,
    pub label: String,
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// Parsed `org.freedesktop.UDisks2.Drive` object.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UdDrive {
    pub path: String,
    pub vendor: String,
    pub model: String,
    pub serial: String,
    pub id: String,
    pub sibling_id: String,
    pub connection_bus: String,
    pub removable: bool,
    pub media_removable: bool,
    pub media_available: bool,
    pub ejectable: bool,
    pub can_power_off: bool,
}

impl UdDrive {
    pub fn parse(path: &str, props: &Props) -> UdDrive {
        let s = |k: &str| {
            props
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let b = |k: &str| props.get(k).and_then(Value::as_bool).unwrap_or(false);
        UdDrive {
            path: path.to_string(),
            vendor: clean(&s("Vendor")),
            model: clean(&s("Model")),
            serial: clean(&s("Serial")),
            id: clean(&s("Id")),
            sibling_id: s("SiblingId"),
            connection_bus: s("ConnectionBus").to_ascii_lowercase(),
            removable: b("Removable"),
            media_removable: b("MediaRemovable"),
            media_available: b("MediaAvailable"),
            ejectable: b("Ejectable"),
            can_power_off: b("CanPowerOff"),
        }
    }

    pub fn is_removable_bus(&self) -> bool {
        matches!(
            self.connection_bus.as_str(),
            "usb" | "sdio" | "firewire" | "ieee1394"
        )
    }

    pub fn is_candidate(&self) -> bool {
        self.removable || self.media_removable || self.ejectable || self.is_removable_bus()
    }

    pub fn display_name(&self) -> String {
        let combined = format!("{} {}", self.vendor.trim(), self.model.trim())
            .trim()
            .to_string();
        if !combined.is_empty() {
            combined
        } else if !self.id.is_empty() {
            self.id.clone()
        } else {
            "Removable drive".into()
        }
    }
}

/// Parsed `org.freedesktop.UDisks2.Block` (plus optional `Filesystem`,
/// `Encrypted`, `Partition`, `PartitionTable`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UdBlock {
    pub path: String,
    pub device: String,
    pub preferred_device: String,
    pub device_number: u64,
    pub size_bytes: u64,
    pub read_only: bool,
    pub drive_path: String,
    pub id_usage: String,
    pub id_type: String,
    pub id_version: String,
    pub id_label: String,
    pub id_uuid: String,
    pub crypto_backing_device: String,
    pub hint_system: bool,
    pub hint_ignore: bool,
    pub hint_auto: bool,
    pub has_fs: bool,
    pub mount_points: Vec<String>,
    pub has_encrypted: bool,
    pub hint_encryption_type: String,
    pub cleartext_device: String,
    pub has_partition_table: bool,
    pub partition_table: String,
}

impl UdBlock {
    pub fn parse(
        path: &str,
        block: &Props,
        fs: Option<&Props>,
        encrypted: Option<&Props>,
        partition: Option<&Props>,
        has_partition_table: bool,
    ) -> Option<UdBlock> {
        let device = block.get("Device").and_then(Value::as_cstr_lossy)?;
        if device.is_empty() {
            return None;
        }
        let s = |m: &Props, k: &str| {
            m.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let b = |m: &Props, k: &str| m.get(k).and_then(Value::as_bool).unwrap_or(false);
        let preferred_device = block
            .get("PreferredDevice")
            .and_then(Value::as_cstr_lossy)
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| device.clone());
        let mount_points = fs
            .and_then(|m| m.get("MountPoints"))
            .and_then(Value::as_cstr_list)
            .unwrap_or_default();
        let hint_encryption_type = encrypted
            .map(|m| s(m, "HintEncryptionType"))
            .unwrap_or_default();
        let cleartext_device = encrypted
            .map(|m| s(m, "CleartextDevice"))
            .filter(|p| !p.is_empty() && p != "/")
            .unwrap_or_default();
        let partition_table = partition
            .map(|m| s(m, "Table"))
            .filter(|p| !p.is_empty() && p != "/")
            .unwrap_or_default();
        let drive_path = s(block, "Drive");
        let crypto_backing_device = s(block, "CryptoBackingDevice");
        Some(UdBlock {
            path: path.to_string(),
            device,
            preferred_device,
            device_number: block
                .get("DeviceNumber")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            size_bytes: block.get("Size").and_then(Value::as_u64).unwrap_or(0),
            read_only: b(block, "ReadOnly"),
            drive_path: if drive_path == "/" {
                String::new()
            } else {
                drive_path
            },
            id_usage: s(block, "IdUsage").to_ascii_lowercase(),
            id_type: s(block, "IdType"),
            id_version: s(block, "IdVersion"),
            id_label: clean(&s(block, "IdLabel")),
            id_uuid: s(block, "IdUUID"),
            crypto_backing_device: if crypto_backing_device == "/" {
                String::new()
            } else {
                crypto_backing_device
            },
            hint_system: b(block, "HintSystem"),
            hint_ignore: b(block, "HintIgnore"),
            hint_auto: b(block, "HintAuto"),
            has_fs: fs.is_some(),
            mount_points,
            has_encrypted: encrypted.is_some(),
            hint_encryption_type,
            cleartext_device,
            has_partition_table,
            partition_table,
        })
    }

    pub fn is_crypto(&self) -> bool {
        self.has_encrypted || self.id_usage == "crypto"
    }

    /// Something UDisks2 can mount. `IdUsage` alone is not enough: a stick
    /// written from an ISO says `filesystem` on the whole disk too, before
    /// its partitions show, and only the partition can be mounted.
    pub fn is_filesystem(&self) -> bool {
        self.has_fs
    }

    pub fn device_basename(&self) -> &str {
        self.device.rsplit('/').next().unwrap_or(&self.device)
    }

    pub fn encryption_label(&self) -> Option<String> {
        if !self.is_crypto() {
            return None;
        }
        let hint = self.hint_encryption_type.trim();
        let ty = self.id_type.trim();
        let ver = self.id_version.trim();
        if ty.eq_ignore_ascii_case("crypto_LUKS") || hint.eq_ignore_ascii_case("luks") {
            return Some(if ver == "2" {
                "LUKS2".into()
            } else if ver == "1" {
                "LUKS1".into()
            } else {
                "LUKS".into()
            });
        }
        if ty.eq_ignore_ascii_case("BitLocker") || hint.eq_ignore_ascii_case("bitlk") {
            return Some("BitLocker".into());
        }
        if !hint.is_empty() {
            return Some(hint.to_ascii_uppercase());
        }
        if !ty.is_empty() {
            return Some(ty.to_string());
        }
        Some("Encrypted".into())
    }
}

/// Overlay of daemon-managed transient state onto freshly scanned UDisks2
/// volumes (flush progress, open-handle blockers, held-while-locked flag,
/// cached `statvfs` usage, actual mount RO flag, and recent errors).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VolumeOverlay {
    pub state: Option<VolumeState>,
    pub used_bytes: Option<u64>,
    pub mounted_ro: Option<bool>,
    pub blockers: Vec<OpenHandle>,
    pub flush: Option<FlushProgress>,
    pub error: Option<String>,
    pub ignored_while_locked: bool,
    pub held_reason: Option<String>,
}

/// Builds the sorted list of removable [`Volume`]s from UDisks2 `Drive` and
/// `Block` objects, folding LUKS backing + cleartext pairs into one row.
pub fn build_volumes(
    drives: &HashMap<String, UdDrive>,
    blocks: &HashMap<String, UdBlock>,
    cfg: &DrivesConfig,
    overlays: &HashMap<String, VolumeOverlay>,
    previous: &[Volume],
    now_ms: u64,
) -> Vec<Volume> {
    if !cfg.enabled {
        return vec![];
    }
    let prev_by_id: HashMap<&str, &Volume> = previous.iter().map(|v| (v.id.as_str(), v)).collect();
    let prev_by_obj: HashMap<&str, &Volume> = previous
        .iter()
        .map(|v| (v.object_path.as_str(), v))
        .collect();

    // Index cleartext blocks by their backing encrypted block object path.
    let mut cleartext_by_backing: HashMap<&str, &UdBlock> = HashMap::new();
    let mut partitioned_parents: HashSet<&str> = HashSet::new();
    for b in blocks.values() {
        if !b.crypto_backing_device.is_empty() {
            cleartext_by_backing.insert(b.crypto_backing_device.as_str(), b);
        }
        if !b.partition_table.is_empty() {
            partitioned_parents.insert(b.partition_table.as_str());
        }
    }

    struct Candidate<'a> {
        block: &'a UdBlock,
        cleartext: Option<&'a UdBlock>,
        drive: Option<&'a UdDrive>,
        rule: Option<MatchedRule>,
        uuid: Option<String>,
    }

    // Collect candidate blocks first so duplicate UUIDs can be disambiguated.
    let mut candidates: Vec<Candidate<'_>> = Vec::new();
    let mut uuid_counts: HashMap<String, usize> = HashMap::new();
    for b in blocks.values() {
        if !b.crypto_backing_device.is_empty() {
            continue;
        }
        if partitioned_parents.contains(b.path.as_str()) {
            continue;
        }
        if !b.is_crypto() && !b.is_filesystem() {
            continue;
        }
        if b.hint_system || b.hint_ignore {
            continue;
        }

        let cleartext = cleartext_by_backing
            .get(b.path.as_str())
            .copied()
            .or_else(|| {
                if !b.cleartext_device.is_empty() {
                    blocks.get(b.cleartext_device.as_str())
                } else {
                    None
                }
            });
        let drive = drives.get(&b.drive_path);
        let rule = find_matched_rule(cfg, b, cleartext);
        if rule.as_ref().is_some_and(|r| r.ignore) {
            continue;
        }

        let removable_drive = drive.is_some_and(UdDrive::is_candidate);
        let explicitly_matched = rule.is_some();
        if !removable_drive && !explicitly_matched {
            continue;
        }
        if drive.is_some_and(|d| d.media_removable && !d.media_available) && b.size_bytes == 0 {
            continue;
        }

        let uuid = if !b.id_uuid.is_empty() {
            Some(b.id_uuid.clone())
        } else if let Some(ct) = cleartext
            && !ct.id_uuid.is_empty()
        {
            Some(ct.id_uuid.clone())
        } else {
            None
        };
        if let Some(u) = &uuid {
            *uuid_counts.entry(u.to_ascii_lowercase()).or_default() += 1;
        }
        candidates.push(Candidate {
            block: b,
            cleartext,
            drive,
            rule,
            uuid,
        });
    }

    // Assign stable IDs: preserve an existing volume's ID when its object_path
    // and UUID still match, so plugging in a clone only suffixes the newcomer.
    let mut assigned_ids: Vec<Option<String>> = vec![None; candidates.len()];
    let mut used_ids: HashSet<String> = HashSet::new();
    for (idx, c) in candidates.iter().enumerate() {
        let Some(prev) = prev_by_obj.get(c.block.path.as_str()).copied() else {
            continue;
        };
        let uuid_same = match (&prev.uuid, &c.uuid) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (None, None) => true,
            _ => false,
        };
        if uuid_same && used_ids.insert(prev.id.clone()) {
            assigned_ids[idx] = Some(prev.id.clone());
        }
    }
    for (idx, c) in candidates.iter().enumerate() {
        if assigned_ids[idx].is_some() {
            continue;
        }
        let dup_uuid = c.uuid.as_deref().is_some_and(|u| {
            uuid_counts
                .get(&u.to_ascii_lowercase())
                .copied()
                .unwrap_or(0)
                > 1
        });
        let mut id = volume_id(c.uuid.as_deref(), dup_uuid, c.drive, c.block);
        if used_ids.contains(&id) {
            id = format!("{id}:{}", c.block.device_basename());
        }
        used_ids.insert(id.clone());
        assigned_ids[idx] = Some(id);
    }

    let mut out = vec![];
    for (
        idx,
        Candidate {
            block: b,
            cleartext,
            drive,
            rule,
            uuid,
        },
    ) in candidates.into_iter().enumerate()
    {
        let encrypted = b.is_crypto();
        let unlocked = encrypted && cleartext.is_some();
        let active = cleartext.unwrap_or(b);
        let mount_point = active.mount_points.iter().find(|m| !m.is_empty()).cloned();
        let id = assigned_ids[idx].take().unwrap_or_default();
        let label = choose_label(active, b, drive);
        let fs_type = if !active.id_type.is_empty() {
            Some(active.id_type.clone())
        } else if !b.id_type.is_empty() {
            Some(b.id_type.clone())
        } else {
            None
        };
        let encryption_label = b.encryption_label();
        let base_state = if mount_point.is_some() {
            VolumeState::Mounted
        } else if encrypted && !unlocked {
            VolumeState::Locked
        } else {
            VolumeState::Unmounted
        };
        let prev = prev_by_id.get(id.as_str()).copied();
        let state_transitioned =
            prev.is_some_and(|p| p.mount_point != mount_point || p.unlocked != unlocked);
        let overlay = overlays.get(&id);
        let overlay_state = if state_transitioned
            && matches!(
                overlay.and_then(|o| o.state),
                Some(VolumeState::Error | VolumeState::EjectBlocked)
            ) {
            None
        } else {
            overlay.and_then(|o| o.state)
        };
        let state = match (overlay_state, base_state) {
            (Some(VolumeState::Flushing), _) => VolumeState::Flushing,
            (Some(VolumeState::EjectBlocked), VolumeState::Mounted) => VolumeState::EjectBlocked,
            (Some(VolumeState::HeldWhileLocked), VolumeState::Unmounted | VolumeState::Locked) => {
                VolumeState::HeldWhileLocked
            }
            (Some(VolumeState::Error), _) => VolumeState::Error,
            (_, s) => s,
        };
        let since_ms = prev
            .filter(|p| p.state == state && p.mount_point == mount_point)
            .map(|p| p.since_ms)
            .unwrap_or(now_ms);
        let used_bytes = if mount_point.is_some() {
            overlay
                .and_then(|o| o.used_bytes)
                .or_else(|| prev.and_then(|p| p.used_bytes))
        } else {
            None
        };
        let read_only =
            active.read_only || b.read_only || overlay.and_then(|o| o.mounted_ro) == Some(true);
        out.push(Volume {
            id,
            object_path: b.path.clone(),
            drive_path: b.drive_path.clone(),
            sibling_id: drive.map(|d| d.sibling_id.clone()).unwrap_or_default(),
            cleartext_object: cleartext.map(|c| c.path.clone()),
            device: if !active.preferred_device.is_empty() {
                active.preferred_device.clone()
            } else {
                active.device.clone()
            },
            backing_device: cleartext.map(|_| b.device.clone()),
            label,
            uuid,
            fs_type,
            encryption_label,
            connection_bus: drive.map(|d| d.connection_bus.clone()).unwrap_or_default(),
            vendor: drive.map(|d| d.vendor.clone()).unwrap_or_default(),
            model: drive.map(|d| d.model.clone()).unwrap_or_default(),
            serial: drive.map(|d| d.serial.clone()).unwrap_or_default(),
            size_bytes: if active.size_bytes > 0 {
                active.size_bytes
            } else {
                b.size_bytes
            },
            used_bytes,
            mount_point,
            read_only,
            encrypted,
            unlocked,
            removable: drive.is_some_and(|d| d.removable || d.media_removable),
            ejectable: drive.is_some_and(|d| d.ejectable),
            can_power_off: drive.is_some_and(|d| d.can_power_off),
            state,
            broker_secret: rule.as_ref().and_then(|r| r.luks_broker_secret.clone()),
            error: if state == VolumeState::Error || state == VolumeState::EjectBlocked {
                overlay.and_then(|o| o.error.clone())
            } else {
                None
            },
            blockers: if state == VolumeState::EjectBlocked {
                overlay.map(|o| o.blockers.clone()).unwrap_or_default()
            } else {
                vec![]
            },
            flush: if state == VolumeState::Flushing {
                overlay.and_then(|o| o.flush.clone())
            } else {
                None
            },
            ignored_while_locked: overlay.is_some_and(|o| o.ignored_while_locked),
            held_reason: if state == VolumeState::HeldWhileLocked {
                overlay.and_then(|o| o.held_reason.clone())
            } else {
                None
            },
            rule_matched: rule.is_some(),
            rule_read_only: rule.as_ref().is_some_and(|r| r.read_only),
            rule_auto_mount: rule.as_ref().and_then(|r| r.auto_mount),
            rule_open_on_mount: rule.as_ref().is_some_and(|r| r.open_on_mount),
            since_ms,
        });
    }

    out.sort_by(|a, b| {
        state_rank(a.state)
            .cmp(&state_rank(b.state))
            .then(a.label.to_lowercase().cmp(&b.label.to_lowercase()))
            .then(a.device.cmp(&b.device))
    });
    out
}

fn state_rank(s: VolumeState) -> u8 {
    match s {
        VolumeState::EjectBlocked => 0,
        VolumeState::Flushing => 1,
        VolumeState::Error => 2,
        VolumeState::HeldWhileLocked => 3,
        VolumeState::Locked => 4,
        VolumeState::Mounted => 5,
        VolumeState::Unmounted => 6,
    }
}

/// Permanently clears stale `Error` and `EjectBlocked` overlays when a
/// volume's mount or unlock state changes, so later rebuilds do not resurrect
/// them.
pub fn clear_transitioned_overlays(
    overlays: &mut HashMap<String, VolumeOverlay>,
    previous: &[Volume],
    built: &[Volume],
) {
    let prev_by_id: HashMap<&str, &Volume> = previous.iter().map(|v| (v.id.as_str(), v)).collect();
    for v in built {
        let Some(p) = prev_by_id.get(v.id.as_str()) else {
            continue;
        };
        // The same UUID on another block device: a stick's partition taking
        // over from its whole disk. What failed there says nothing here.
        if p.mount_point == v.mount_point
            && p.unlocked == v.unlocked
            && p.object_path == v.object_path
        {
            continue;
        }
        if let Some(o) = overlays.get_mut(&v.id)
            && matches!(
                o.state,
                Some(VolumeState::Error | VolumeState::EjectBlocked)
            )
        {
            o.state = None;
            o.error = None;
            o.blockers.clear();
        }
    }
}

/// Finds any sibling block device on the same physical drive or sharing the
/// same UDisks2 `SiblingId` (two-slot card readers, hidden/ignored/system
/// partitions) that is currently mounted or unlocked, so PowerOff/Eject and
/// "Safe to remove" stay honest.
pub fn active_drive_siblings(
    drives: &HashMap<String, UdDrive>,
    blocks: &HashMap<String, UdBlock>,
    target: &Volume,
) -> Vec<String> {
    let target_sibling_id = drives
        .get(&target.drive_path)
        .map(|d| d.sibling_id.as_str())
        .filter(|s| !s.is_empty());
    if target.drive_path.is_empty() && target_sibling_id.is_none() {
        return vec![];
    }
    let mut active = Vec::new();
    for b in blocks.values() {
        let same_drive = !target.drive_path.is_empty() && b.drive_path == target.drive_path;
        let same_sibling = target_sibling_id.is_some_and(|sid| {
            drives
                .get(&b.drive_path)
                .is_some_and(|d| !d.sibling_id.is_empty() && d.sibling_id == sid)
        });
        if !same_drive && !same_sibling {
            continue;
        }
        if b.path == target.object_path
            || target.cleartext_object.as_deref() == Some(b.path.as_str())
        {
            continue;
        }
        if b.crypto_backing_device == target.object_path {
            continue;
        }
        let is_mounted = b.mount_points.iter().any(|m| !m.is_empty());
        let is_unlocked = !b.cleartext_device.is_empty() || !b.crypto_backing_device.is_empty();
        if is_mounted || is_unlocked {
            let name = if !b.id_label.is_empty() {
                b.id_label.clone()
            } else {
                b.device.clone()
            };
            if !active.contains(&name) {
                active.push(name);
            }
        }
    }
    active.sort();
    active
}

/// Merged view of all `[[drives.device]]` rules matching either the backing
/// block UUID or an unlocked container's inner filesystem UUID. Safety flags
/// (`ignore`, `read_only`, `auto_mount = false`) win conservatively.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MatchedRule {
    pub ignore: bool,
    pub read_only: bool,
    pub open_on_mount: bool,
    pub auto_mount: Option<bool>,
    pub luks_broker_secret: Option<String>,
}

pub fn find_matched_rule(
    cfg: &DrivesConfig,
    backing: &UdBlock,
    cleartext: Option<&UdBlock>,
) -> Option<MatchedRule> {
    let mut merged: Option<MatchedRule> = None;
    for r in &cfg.device {
        let matches = (!backing.id_uuid.is_empty()
            && r.uuid.eq_ignore_ascii_case(&backing.id_uuid))
            || cleartext.is_some_and(|ct| {
                !ct.id_uuid.is_empty() && r.uuid.eq_ignore_ascii_case(&ct.id_uuid)
            });
        if !matches {
            continue;
        }
        let m = merged.get_or_insert_with(MatchedRule::default);
        m.ignore |= r.ignore;
        m.read_only |= r.read_only;
        m.open_on_mount |= r.open_on_mount;
        m.auto_mount = match (m.auto_mount, r.auto_mount) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), _) | (_, Some(true)) => Some(true),
            (None, None) => None,
        };
        if m.luks_broker_secret.is_none() {
            m.luks_broker_secret = r.luks_broker_secret.clone();
        }
    }
    merged
}

fn volume_id(
    uuid: Option<&str>,
    dup_uuid: bool,
    drive: Option<&UdDrive>,
    block: &UdBlock,
) -> String {
    if let Some(u) = uuid {
        if dup_uuid {
            return format!("uuid:{u}:{}", block.device_basename());
        }
        return format!("uuid:{u}");
    }
    if let Some(d) = drive {
        if !d.id.is_empty() {
            return format!("drive:{}:{}", d.id, block.device_basename());
        }
        if !d.serial.is_empty() {
            return format!("serial:{}:{}", d.serial, block.device_basename());
        }
    }
    format!("dev:{}", block.device_basename())
}

fn choose_label(active: &UdBlock, backing: &UdBlock, drive: Option<&UdDrive>) -> String {
    if !active.id_label.is_empty() {
        return active.id_label.clone();
    }
    if !backing.id_label.is_empty() {
        return backing.id_label.clone();
    }
    if let Some(d) = drive {
        let name = d.display_name();
        if !name.is_empty() && name != "Removable drive" {
            return name;
        }
    }
    backing.device_basename().to_string()
}

/// Checks whether `target` (from `/proc/<pid>/fd/*`, `cwd`, `root`, or `maps`)
/// resides at or inside `mount_point`, respecting path boundaries and stripping
/// the kernel's `" (deleted)"` suffix.
pub fn matches_mount(target: &str, mount_point: &str) -> bool {
    let mp = mount_point.trim_end_matches('/');
    if mp.is_empty() {
        return target.starts_with('/');
    }
    let clean = target.strip_suffix(" (deleted)").unwrap_or(target);
    if clean == mp {
        return true;
    }
    clean
        .strip_prefix(mp)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Tracks block write counters and in-flight I/O during a `syncfs` flush
/// without fabricating percentages from global `/proc/meminfo`.
#[derive(Debug, Clone)]
pub struct FlushTracker {
    pub started_ms: u64,
    pub start_written_bytes: u64,
    last_ms: u64,
    last_written_bytes: u64,
    rate_bps: f64,
}

impl FlushTracker {
    pub fn new(started_ms: u64, start_written_bytes: u64) -> Self {
        FlushTracker {
            started_ms,
            start_written_bytes,
            last_ms: started_ms,
            last_written_bytes: start_written_bytes,
            rate_bps: 0.0,
        }
    }

    pub fn sample(
        &mut self,
        now_ms: u64,
        current_written_bytes: u64,
        inflight_ios: u64,
    ) -> FlushProgress {
        let flushed = current_written_bytes.saturating_sub(self.start_written_bytes);
        let dt_ms = now_ms.saturating_sub(self.last_ms);
        if dt_ms >= 50 {
            let delta = current_written_bytes.saturating_sub(self.last_written_bytes);
            let instant = delta as f64 / (dt_ms as f64 / 1000.0);
            self.rate_bps = if self.rate_bps <= 0.0 {
                instant
            } else {
                self.rate_bps * 0.65 + instant * 0.35
            };
            self.last_ms = now_ms;
            self.last_written_bytes = current_written_bytes;
        }
        FlushProgress {
            started_ms: self.started_ms,
            bytes_flushed: flushed,
            baseline_dirty_bytes: None,
            remaining_bytes: None,
            percent: None,
            rate_bps: self.rate_bps,
            inflight_ios,
        }
    }
}

/// Validates a credential-broker environment variable name (`[A-Z_][A-Z0-9_]*`).
pub fn is_valid_broker_secret(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_uppercase() || first == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Formats a byte count cleanly with binary units (`64 MiB`, `14.2 GiB`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.1} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        if b >= 100.0 * MIB {
            format!("{:.0} MiB", b / MIB)
        } else {
            format!("{:.1} MiB", b / MIB)
        }
    } else if b >= KIB {
        format!("{:.0} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats a transfer rate in decimal units (`42.5 MB/s`, `810 KB/s`).
pub fn format_rate(bps: f64) -> String {
    if bps <= 0.0 {
        return "0 B/s".into();
    }
    if bps >= 1_000_000_000.0 {
        format!("{:.1} GB/s", bps / 1_000_000_000.0)
    } else if bps >= 1_000_000.0 {
        format!("{:.1} MB/s", bps / 1_000_000.0)
    } else if bps >= 1_000.0 {
        format!("{:.0} KB/s", bps / 1_000.0)
    } else {
        format!("{bps:.0} B/s")
    }
}

/// Parses field 7 (sectors written, 512 bytes each) from `/sys/block/.../stat`.
pub fn parse_block_written_bytes(stat_line: &str) -> Option<u64> {
    let sectors = stat_line.split_whitespace().nth(6)?.parse::<u64>().ok()?;
    Some(sectors.saturating_mul(512))
}

/// Parses read + write in-flight I/O counts from `/sys/block/<disk>/inflight`.
pub fn parse_block_inflight(line: &str) -> u64 {
    line.split_whitespace()
        .filter_map(|s| s.parse::<u64>().ok())
        .sum()
}

/// Overwrites a `String`'s UTF-8 buffer with zero bytes using volatile writes
/// and clears it. Used on request line buffers and passphrases.
pub fn zeroize_string(s: &mut String) {
    // SAFETY: writing zeroes produces valid UTF-8 (`\0`) bytes until `clear()`.
    let bytes = unsafe { s.as_bytes_mut() };
    for b in bytes.iter_mut() {
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    s.clear();
}

/// Best-effort zeroizing string wrapper with a redacting `Debug` impl.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(s: String) -> Self {
        SecretString(s)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}

impl Serialize for SecretString {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(SecretString(s))
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        zeroize_string(&mut self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DriveRule;

    fn usb_drive(path: &str, model: &str) -> UdDrive {
        UdDrive {
            path: path.into(),
            vendor: "SanDisk".into(),
            model: model.into(),
            connection_bus: "usb".into(),
            removable: true,
            media_available: true,
            ejectable: true,
            can_power_off: true,
            ..Default::default()
        }
    }

    fn part_block(path: &str, dev: &str, drive: &str, uuid: &str, label: &str) -> UdBlock {
        UdBlock {
            path: path.into(),
            device: dev.into(),
            preferred_device: dev.into(),
            size_bytes: 32_000_000_000,
            drive_path: drive.into(),
            id_usage: "filesystem".into(),
            id_type: "exfat".into(),
            id_label: label.into(),
            id_uuid: uuid.into(),
            has_fs: true,
            mount_points: vec![format!("/media/{label}")],
            ..Default::default()
        }
    }

    /// A stick written from an ISO: the kernel announces the whole disk
    /// first, which says it is a filesystem and cannot be mounted. Only the
    /// partition is a volume.
    #[test]
    fn an_iso_stick_is_its_partition() {
        let mut drives = HashMap::new();
        drives.insert("/d/usb".into(), usb_drive("/d/usb", "Extreme"));
        let mut disk = part_block("/b/sda", "/dev/sda", "/d/usb", "2026-12", "ARCH");
        disk.has_fs = false;
        disk.mount_points.clear();
        let mut blocks = HashMap::from([("/b/sda".to_string(), disk)]);
        let cfg = DrivesConfig::default();
        let none = HashMap::new();
        assert!(build_volumes(&drives, &blocks, &cfg, &none, &[], 1).is_empty());
        let mut part = part_block("/b/sda1", "/dev/sda1", "/d/usb", "2026-12", "ARCH");
        part.partition_table = "/b/sda".into();
        blocks.insert("/b/sda1".into(), part);
        let vols = build_volumes(&drives, &blocks, &cfg, &none, &[], 2);
        assert_eq!(vols.len(), 1);
        assert_eq!(vols[0].device, "/dev/sda1");
        // An error left from the whole disk does not follow the UUID.
        let mut was = vols[0].clone();
        was.object_path = "/b/sda".into();
        let mut overlays = HashMap::from([(
            vols[0].id.clone(),
            VolumeOverlay {
                state: Some(VolumeState::Error),
                error: Some("mount failed".into()),
                ..Default::default()
            },
        )]);
        clear_transitioned_overlays(&mut overlays, &[was], &vols);
        assert_eq!(overlays[&vols[0].id].state, None);
    }

    #[test]
    fn merges_luks_backing_and_cleartext_into_one_volume() {
        let mut drives = HashMap::new();
        drives.insert("/d/usb".into(), usb_drive("/d/usb", "Extreme"));
        let mut blocks = HashMap::new();
        blocks.insert(
            "/b/sdb".into(),
            UdBlock {
                path: "/b/sdb".into(),
                device: "/dev/sdb".into(),
                preferred_device: "/dev/sdb".into(),
                drive_path: "/d/usb".into(),
                has_partition_table: true,
                ..Default::default()
            },
        );
        blocks.insert(
            "/b/sdb1".into(),
            UdBlock {
                path: "/b/sdb1".into(),
                device: "/dev/sdb1".into(),
                preferred_device: "/dev/sdb1".into(),
                size_bytes: 64_000_000_000,
                drive_path: "/d/usb".into(),
                id_usage: "crypto".into(),
                id_type: "crypto_LUKS".into(),
                id_version: "2".into(),
                id_uuid: "luks-uuid-1".into(),
                has_encrypted: true,
                hint_encryption_type: "LUKS".into(),
                cleartext_device: "/b/dm0".into(),
                partition_table: "/b/sdb".into(),
                ..Default::default()
            },
        );
        blocks.insert(
            "/b/dm0".into(),
            UdBlock {
                path: "/b/dm0".into(),
                device: "/dev/dm-0".into(),
                preferred_device: "/dev/mapper/luks-1".into(),
                size_bytes: 63_900_000_000,
                drive_path: "/d/usb".into(),
                id_usage: "filesystem".into(),
                id_type: "ext4".into(),
                id_label: "Vault".into(),
                id_uuid: "fs-uuid-2".into(),
                crypto_backing_device: "/b/sdb1".into(),
                has_fs: true,
                mount_points: vec!["/media/Vault".into()],
                ..Default::default()
            },
        );

        let cfg = DrivesConfig {
            device: vec![DriveRule {
                uuid: "luks-uuid-1".into(),
                read_only: true,
                luks_broker_secret: Some("VAULT_LUKS_KEY".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let vols = build_volumes(&drives, &blocks, &cfg, &HashMap::new(), &[], 1000);
        assert_eq!(vols.len(), 1);
        let v = &vols[0];
        assert_eq!(v.id, "uuid:luks-uuid-1");
        assert_eq!(v.object_path, "/b/sdb1");
        assert_eq!(v.cleartext_object.as_deref(), Some("/b/dm0"));
        assert_eq!(v.backing_device.as_deref(), Some("/dev/sdb1"));
        assert_eq!(v.device, "/dev/mapper/luks-1");
        assert_eq!(v.encryption_label.as_deref(), Some("LUKS2"));
        assert_eq!(v.label, "Vault");
        assert_eq!(v.mount_point.as_deref(), Some("/media/Vault"));
        assert!(v.encrypted && v.unlocked);
        // Rule read_only must NOT fake the RO badge when mounted rw.
        assert!(!v.read_only);
        // LUKS sysfs counters use the backing block device.
        assert_eq!(
            v.sysfs_block_name(),
            Some(("sdb".into(), Some("sdb1".into())))
        );
        assert_eq!(v.broker_secret.as_deref(), Some("VAULT_LUKS_KEY"));
        assert_eq!(v.state, VolumeState::Mounted);
    }

    #[test]
    fn disambiguates_duplicate_uuids_and_clears_stale_error() {
        let mut drives = HashMap::new();
        drives.insert("/d/u1".into(), usb_drive("/d/u1", "Stick 1"));
        drives.insert("/d/u2".into(), usb_drive("/d/u2", "Stick 2"));
        let mut blocks = HashMap::new();
        let b1 = part_block("/b/sdb1", "/dev/sdb1", "/d/u1", "DUP-1", "ISO");
        let b2 = part_block("/b/sdc1", "/dev/sdc1", "/d/u2", "DUP-1", "ISO");
        blocks.insert(b1.path.clone(), b1);
        blocks.insert(b2.path.clone(), b2);
        let vols = build_volumes(
            &drives,
            &blocks,
            &DrivesConfig::default(),
            &HashMap::new(),
            &[],
            10,
        );
        assert_eq!(vols.len(), 2);
        assert_ne!(vols[0].id, vols[1].id);
        assert!(vols.iter().all(|v| v.id.starts_with("uuid:DUP-1:")));

        // Error clears when mount state transitions (e.g. external mount won race).
        let mut unmounted = blocks.clone();
        unmounted.remove("/b/sdc1");
        unmounted.get_mut("/b/sdb1").unwrap().mount_points.clear();
        let mut overlays = HashMap::new();
        overlays.insert(
            "uuid:DUP-1".into(),
            VolumeOverlay {
                state: Some(VolumeState::Error),
                error: Some("AlreadyMounted".into()),
                ..Default::default()
            },
        );
        let prev = build_volumes(
            &drives,
            &unmounted,
            &DrivesConfig::default(),
            &overlays,
            &[],
            20,
        );
        assert_eq!(prev[0].state, VolumeState::Error);
        unmounted
            .get_mut("/b/sdb1")
            .unwrap()
            .mount_points
            .push("/media/ISO".into());
        let after = build_volumes(
            &drives,
            &unmounted,
            &DrivesConfig::default(),
            &overlays,
            &prev,
            30,
        );
        clear_transitioned_overlays(&mut overlays, &prev, &after);
        assert_eq!(after[0].state, VolumeState::Mounted);
        assert!(after[0].error.is_none());
        // Third rebuild (e.g. statvfs usage thread) must NOT resurrect Error.
        let third = build_volumes(
            &drives,
            &unmounted,
            &DrivesConfig::default(),
            &overlays,
            &after,
            40,
        );
        assert_eq!(third[0].state, VolumeState::Mounted);
        assert!(third[0].error.is_none());

        // Same 3-build check for EjectBlocked across unmount -> remount.
        overlays.insert(
            "uuid:DUP-1".into(),
            VolumeOverlay {
                state: Some(VolumeState::EjectBlocked),
                error: Some("held open".into()),
                blockers: vec![OpenHandle {
                    pid: 42,
                    app: "mpv".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let blk1 = build_volumes(
            &drives,
            &unmounted,
            &DrivesConfig::default(),
            &overlays,
            &third,
            50,
        );
        assert_eq!(blk1[0].state, VolumeState::EjectBlocked);
        unmounted.get_mut("/b/sdb1").unwrap().mount_points.clear();
        let blk2 = build_volumes(
            &drives,
            &unmounted,
            &DrivesConfig::default(),
            &overlays,
            &blk1,
            60,
        );
        clear_transitioned_overlays(&mut overlays, &blk1, &blk2);
        assert_eq!(blk2[0].state, VolumeState::Unmounted);
        unmounted
            .get_mut("/b/sdb1")
            .unwrap()
            .mount_points
            .push("/media/ISO".into());
        let blk3 = build_volumes(
            &drives,
            &unmounted,
            &DrivesConfig::default(),
            &overlays,
            &blk2,
            70,
        );
        assert_eq!(blk3[0].state, VolumeState::Mounted);
        assert!(blk3[0].blockers.is_empty());
    }

    #[test]
    fn preserves_existing_id_when_clone_arrives() {
        let mut drives = HashMap::new();
        drives.insert("/d/u1".into(), usb_drive("/d/u1", "Stick 1"));
        drives.insert("/d/u2".into(), usb_drive("/d/u2", "Stick 2"));
        let mut blocks = HashMap::new();
        let b1 = part_block("/b/sdb1", "/dev/sdb1", "/d/u1", "CLONE", "ISO");
        blocks.insert(b1.path.clone(), b1);
        let first = build_volumes(
            &drives,
            &blocks,
            &DrivesConfig::default(),
            &HashMap::new(),
            &[],
            10,
        );
        assert_eq!(first[0].id, "uuid:CLONE");
        let b2 = part_block("/b/sdc1", "/dev/sdc1", "/d/u2", "CLONE", "ISO");
        blocks.insert(b2.path.clone(), b2);
        let second = build_volumes(
            &drives,
            &blocks,
            &DrivesConfig::default(),
            &HashMap::new(),
            &first,
            20,
        );
        assert_eq!(second.len(), 2);
        let existing = second.iter().find(|v| v.object_path == "/b/sdb1").unwrap();
        let newcomer = second.iter().find(|v| v.object_path == "/b/sdc1").unwrap();
        assert_eq!(existing.id, "uuid:CLONE");
        assert_eq!(newcomer.id, "uuid:CLONE:sdc1");
    }

    #[test]
    fn finds_hidden_active_siblings_on_same_drive_and_sibling_id() {
        let mut drives = HashMap::new();
        let mut d1 = usb_drive("/d/usb1", "Reader SD");
        d1.sibling_id = "reader-xyz".into();
        let mut d2 = usb_drive("/d/usb2", "Reader CF");
        d2.sibling_id = "reader-xyz".into();
        drives.insert(d1.path.clone(), d1);
        drives.insert(d2.path.clone(), d2);
        let mut blocks = HashMap::new();
        let b1 = part_block("/b/sdb1", "/dev/sdb1", "/d/usb1", "u1", "P1");
        let mut b2 = part_block("/b/sdb2", "/dev/sdb2", "/d/usb1", "u2", "HIDDEN");
        b2.hint_ignore = true;
        let b3 = part_block("/b/sdc1", "/dev/sdc1", "/d/usb2", "u3", "CF");
        blocks.insert(b1.path.clone(), b1);
        blocks.insert(b2.path.clone(), b2);
        blocks.insert(b3.path.clone(), b3);
        let vols = build_volumes(
            &drives,
            &blocks,
            &DrivesConfig::default(),
            &HashMap::new(),
            &[],
            10,
        );
        let p1 = vols.iter().find(|v| v.label == "P1").unwrap();
        assert_eq!(
            active_drive_siblings(&drives, &blocks, p1),
            vec!["CF", "HIDDEN"]
        );
    }

    #[test]
    fn inner_fs_uuid_rule_sets_volume_rule_fields() {
        let mut drives = HashMap::new();
        drives.insert("/d/usb".into(), usb_drive("/d/usb", "Vault"));
        let mut blocks = HashMap::new();
        blocks.insert(
            "/b/sdb1".into(),
            UdBlock {
                path: "/b/sdb1".into(),
                device: "/dev/sdb1".into(),
                preferred_device: "/dev/sdb1".into(),
                size_bytes: 64_000_000_000,
                drive_path: "/d/usb".into(),
                id_usage: "crypto".into(),
                id_type: "crypto_LUKS".into(),
                id_version: "2".into(),
                id_uuid: "luks-outer".into(),
                has_encrypted: true,
                cleartext_device: "/b/dm0".into(),
                ..Default::default()
            },
        );
        blocks.insert(
            "/b/dm0".into(),
            UdBlock {
                path: "/b/dm0".into(),
                device: "/dev/dm-0".into(),
                preferred_device: "/dev/mapper/luks-outer".into(),
                size_bytes: 63_000_000_000,
                drive_path: "/d/usb".into(),
                id_usage: "filesystem".into(),
                id_type: "ext4".into(),
                id_label: "Secret".into(),
                id_uuid: "inner-fs-uuid".into(),
                crypto_backing_device: "/b/sdb1".into(),
                has_fs: true,
                ..Default::default()
            },
        );
        let cfg = DrivesConfig {
            device: vec![DriveRule {
                uuid: "inner-fs-uuid".into(),
                read_only: true,
                auto_mount: Some(false),
                open_on_mount: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let vols = build_volumes(&drives, &blocks, &cfg, &HashMap::new(), &[], 100);
        assert_eq!(vols.len(), 1);
        assert!(vols[0].rule_matched);
        assert!(vols[0].rule_read_only);
        assert_eq!(vols[0].rule_auto_mount, Some(false));
        assert!(vols[0].rule_open_on_mount);

        // When both outer LUKS and inner FS match rules, safety flags merge (OR).
        let both_cfg = DrivesConfig {
            device: vec![
                DriveRule {
                    uuid: "luks-outer".into(),
                    read_only: false,
                    auto_mount: Some(true),
                    luks_broker_secret: Some("VAULT_KEY".into()),
                    ..Default::default()
                },
                DriveRule {
                    uuid: "inner-fs-uuid".into(),
                    read_only: true,
                    auto_mount: Some(false),
                    open_on_mount: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let merged = build_volumes(&drives, &blocks, &both_cfg, &HashMap::new(), &[], 110);
        assert!(merged[0].rule_read_only);
        assert_eq!(merged[0].rule_auto_mount, Some(false));
        assert!(merged[0].rule_open_on_mount);
        assert_eq!(merged[0].broker_secret.as_deref(), Some("VAULT_KEY"));
    }

    #[test]
    fn sanitizes_untrusted_drive_and_block_strings() {
        let mut dprops = Props::new();
        dprops.insert("Vendor".into(), Value::Str("San\x1b[31mDisk\n".into()));
        dprops.insert("Model".into(), Value::Str("Ex\ttreme\r\n".into()));
        dprops.insert("Serial".into(), Value::Str("SN\x07123".into()));
        dprops.insert("Id".into(), Value::Str("usb\n-id".into()));
        let d = UdDrive::parse("/d/u", &dprops);
        assert_eq!(d.vendor, "San[31mDisk");
        assert_eq!(d.model, "Extreme");
        assert_eq!(d.serial, "SN123");
        assert_eq!(d.id, "usb-id");

        let mut bprops = Props::new();
        bprops.insert("Device".into(), Value::Bytes(b"/dev/sdb1\0".to_vec()));
        bprops.insert(
            "IdLabel".into(),
            Value::Str("USB\x1b]0;evil\x07\nSTICK".into()),
        );
        let b = UdBlock::parse("/b/sdb1", &bprops, None, None, None, false).unwrap();
        assert!(!b.id_label.contains('\x1b'));
        assert!(!b.id_label.contains('\n'));
        assert!(!b.id_label.contains('\x07'));
        assert_eq!(b.id_label, "USB]0;evilSTICK");
    }

    #[test]
    fn filters_system_and_ignored_volumes() {
        let mut drives = HashMap::new();
        drives.insert("/d/usb".into(), usb_drive("/d/usb", "Stick"));
        let mut blocks = HashMap::new();
        let mut sys = part_block("/b/nvme0n1p1", "/dev/nvme0n1p1", "/d/nvme", "sys", "root");
        sys.hint_system = true;
        blocks.insert(sys.path.clone(), sys);
        let mut ign = part_block("/b/sda1", "/dev/sda1", "/d/usb", "ign", "Hidden");
        ign.hint_ignore = true;
        blocks.insert(ign.path.clone(), ign);
        let keep = part_block("/b/sdb1", "/dev/sdb1", "/d/usb", "keep", "SDCARD");
        blocks.insert(keep.path.clone(), keep);

        let vols = build_volumes(
            &drives,
            &blocks,
            &DrivesConfig::default(),
            &HashMap::new(),
            &[],
            10,
        );
        assert_eq!(vols.len(), 1);
        assert_eq!(vols[0].label, "SDCARD");
    }

    #[test]
    fn matches_mount_respects_boundaries_and_deleted_suffix() {
        assert!(matches_mount("/media/SD", "/media/SD"));
        assert!(matches_mount("/media/SD/DCIM/a.jpg", "/media/SD"));
        assert!(matches_mount("/media/SD/tmp (deleted)", "/media/SD/"));
        assert!(!matches_mount("/media/SD2/file", "/media/SD"));
        assert!(!matches_mount("/media/SDCARD", "/media/SD"));
    }

    #[test]
    fn flush_tracker_never_fabricates_percent() {
        let mut t = FlushTracker::new(0, 1000);
        let p = t.sample(500, 1000 + 2_000_000, 3);
        assert_eq!(p.bytes_flushed, 2_000_000);
        assert_eq!(p.baseline_dirty_bytes, None);
        assert_eq!(p.percent, None);
        assert_eq!(p.remaining_bytes, None);
        assert_eq!(p.inflight_ios, 3);
        assert!((p.rate_bps - 4_000_000.0).abs() < 1.0);
    }

    #[test]
    fn secret_string_redacts_debug_and_validates_names() {
        let s = SecretString::new("super-secret".into());
        assert!(!format!("{s:?}").contains("super-secret"));
        assert_eq!(format!("{s:?}"), "SecretString([REDACTED])");
        assert!(is_valid_broker_secret("VAULT_LUKS_KEY"));
        assert!(!is_valid_broker_secret("vault-key"));
        assert!(!is_valid_broker_secret(""));
    }

    #[test]
    fn parses_sysfs_stats_and_encryption_labels() {
        let stat = "10 0 20 0 5 0 200 0 0 0 0";
        assert_eq!(parse_block_written_bytes(stat), Some(200 * 512));
        assert_eq!(parse_block_inflight("2 5\n"), 7);
        let b = UdBlock {
            id_usage: "crypto".into(),
            id_type: "crypto_LUKS".into(),
            id_version: "1".into(),
            has_encrypted: true,
            ..Default::default()
        };
        assert_eq!(b.encryption_label().as_deref(), Some("LUKS1"));
        let bl = UdBlock {
            id_usage: "crypto".into(),
            id_type: "BitLocker".into(),
            has_encrypted: true,
            ..Default::default()
        };
        assert_eq!(bl.encryption_label().as_deref(), Some("BitLocker"));
    }

    #[test]
    fn formatting_helpers() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(64 * 1024 * 1024), "64.0 MiB");
        assert_eq!(format_bytes(128 * 1024 * 1024), "128 MiB");
        assert_eq!(format_bytes(14 * 1024 * 1024 * 1024), "14.0 GiB");
        assert_eq!(format_rate(42_500_000.0), "42.5 MB/s");
        assert_eq!(format_rate(0.0), "0 B/s");
    }
}
