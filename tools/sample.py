#!/usr/bin/env python3
"""Writes a sample snapshot for `coupler-board --shot`: a mouse, a headset
running low, a soundbar that is not connected and two key lights on their
camera preset, with a few log lines. No daemon involved.

    python3 tools/sample.py > /tmp/snap.json
    coupler-board --shot out.png /tmp/snap.json devices
"""

import json
import time

now = int(time.time() * 1000)
hour = 3_600_000


def dev(id, kind, name, connected, pct=None, charging=None, via="bluetooth", **extra):
    d = {
        "id": id, "kind": kind, "name": name, "connected": connected,
        "battery_percent": pct, "charging": charging, "via": via,
        "since": now - 2 * hour,
    }
    d.update(extra)
    return d


light = lambda on, b: {"on": on, "brightness": b, "mireds": 312}
snap = {
    "devices": [
        dev("bt:df:53:2c:74:9a:18", "mouse", "MX Master 3S", True, 85, False, address="DF:53:2C:74:9A:18", hours_left=455.3),
        dev("hid:1038:12e0", "headset", "Arctis Nova Pro", True, 45, False, via="base-station", hours_left=5.6, tuning={"sidetone": 64, "eq": 2}),
        dev("bt:7c:96:d2:1d:71:d0", "other", "Razer Leviathan", False, address="7C:96:D2:1D:71:D0"),
        dev("light:left", "lights", "Left light", True, via="network", light=light(True, 36), role="key"),
        dev("light:right", "lights", "Right light", True, via="network", light=light(True, 11), role="fill"),
    ],
    "lights": {
        "configured": 2, "reachable": 2, "on": True, "preset": "camera",
        "presets": [
            {"name": "camera", "summary": "key 36 \u00b7 fill 11 \u00b7 3205K"},
            {"name": "evening", "summary": "key 14 \u00b7 fill 8 \u00b7 2905K"},
        ],
        "default_preset": "camera",
    },
    "level": "amber",
    "lamp": "hid:1038:12e0",
    "thresholds": {"amber": 25, "red": 10, "amber_hours": 8},
    "bluetooth": True,
    "adapter": {
        "state": "healthy",
        "hci": "hci0",
        "label": "UB500",
        "onboard_disabled": True,
        "autosuspend_off": True,
        "can_reset_ub500": False,
    },
    "pairing": {
        "discovering": True,
        "discover_until_ms": now + 102_000,
        "nearby": [
            {"address": "C4:11:22:33:44:55", "name": "MX Keys S", "kind": "keyboard", "rssi": -46, "transport": "le"},
            {"address": "D0:11:22:33:44:66", "name": "Xbox Wireless Controller", "kind": "controller", "rssi": -58, "transport": "classic"},
        ],
        "unnamed": [
            {"address": "5C:1F:8A:90:22:1B", "name": "5C:1F:8A:90:22:1B", "kind": "other", "rssi": -79, "unnamed": True, "vendor": "Apple", "transport": "le"},
        ],
        "confirm": {"address": "C4:11:22:33:44:55", "name": "MX Keys S", "passkey": "042917", "deadline_ms": now + 24_000},
    },
    "calls": [{
        "device": "hid:1038:12e0", "name": "Arctis Nova Pro", "hours_left": 5.6,
        "call": {"uid": "c", "title": "Stand up", "start": now + 2 * hour, "end": now + 6 * hour},
    }],
    "log": [
        {"id": "hid:1038:12e0", "name": "Arctis Nova Pro", "at": now - hour, "what": "connected"},
        {"id": "bt:df:53:2c:74:9a:18", "name": "MX Master 3S", "at": now - 6 * hour, "what": "connected"},
        {"id": "bt:df:53:2c:74:9a:18", "name": "MX Master 3S", "at": now - 7 * hour, "what": "disconnected"},
    ],
    "volumes": [
        {
            "id": "uuid:usb-busy-1",
            "object_path": "/org/freedesktop/UDisks2/block_devices/sdb1",
            "drive_path": "/org/freedesktop/UDisks2/drives/SanDisk_Extreme",
            "device": "/dev/sdb1",
            "label": "STEAMDECK",
            "uuid": "8A2F-91CC",
            "fs_type": "exfat",
            "connection_bus": "usb",
            "vendor": "SanDisk",
            "model": "Extreme",
            "serial": "SD01",
            "size_bytes": 256 * 1024 * 1024 * 1024,
            "used_bytes": 148 * 1024 * 1024 * 1024,
            "mount_point": "/media/STEAMDECK",
            "removable": True,
            "ejectable": True,
            "can_power_off": True,
            "state": "eject-blocked",
            "error": "held open by kitty (PID 4120)",
            "blockers": [
                {
                    "pid": 4120,
                    "comm": "zsh",
                    "app": "kitty",
                    "window_id": "42",
                    "workspace": "ws 2",
                    "kind": "cwd",
                    "path": "/media/STEAMDECK/Emulation/roms",
                    "write_count": 0,
                    "fd_count": 1,
                },
                {
                    "pid": 8831,
                    "comm": "ffmpeg",
                    "app": "ffmpeg",
                    "kind": "fd-write",
                    "path": "/media/STEAMDECK/capture/clip-04.mkv",
                    "write_count": 1,
                    "fd_count": 2,
                },
            ],
            "since_ms": now - 30 * 60_000,
        },
        {
            "id": "uuid:sd-flush-2",
            "object_path": "/org/freedesktop/UDisks2/block_devices/mmcblk0p1",
            "drive_path": "/org/freedesktop/UDisks2/drives/SD_Card",
            "device": "/dev/mmcblk0p1",
            "label": "CAMERA_SD",
            "uuid": "4C10-AA82",
            "fs_type": "vfat",
            "connection_bus": "sdio",
            "size_bytes": 64 * 1024 * 1024 * 1024,
            "used_bytes": 19 * 1024 * 1024 * 1024,
            "mount_point": "/media/CAMERA_SD",
            "removable": True,
            "ejectable": True,
            "can_power_off": False,
            "state": "flushing",
            "flush": {
                "started_ms": now - 4200,
                "bytes_flushed": 41 * 1024 * 1024,
                "rate_bps": 38_400_000.0,
                "inflight_ios": 6,
            },
            "since_ms": now - 4200,
        },
        {
            "id": "uuid:luks-vault-3",
            "object_path": "/org/freedesktop/UDisks2/block_devices/sdc1",
            "drive_path": "/org/freedesktop/UDisks2/drives/Samsung_T7",
            "device": "/dev/sdc1",
            "label": "BACKUP_VAULT",
            "uuid": "e29f1a4b-6c30-4f9e-9a12-8b77cc30e111",
            "fs_type": "crypto_LUKS",
            "encryption_label": "LUKS2",
            "connection_bus": "usb",
            "size_bytes": 1000 * 1024 * 1024 * 1024,
            "encrypted": True,
            "unlocked": False,
            "removable": True,
            "can_power_off": True,
            "state": "locked",
            "broker_secret": "BACKUP_VAULT_LUKS",
            "since_ms": now - 12 * 60_000,
        },
        {
            "id": "uuid:usb-ok-4",
            "object_path": "/org/freedesktop/UDisks2/block_devices/sdd1",
            "drive_path": "/org/freedesktop/UDisks2/drives/PNY_USB",
            "device": "/dev/sdd1",
            "label": "PROJECTS",
            "uuid": "9021-BB12",
            "fs_type": "ext4",
            "connection_bus": "usb",
            "size_bytes": 128 * 1024 * 1024 * 1024,
            "used_bytes": 42 * 1024 * 1024 * 1024,
            "mount_point": "/media/PROJECTS",
            "removable": True,
            "can_power_off": True,
            "state": "mounted",
            "since_ms": now - 3 * hour,
        },
    ],
    "session_locked": False,
    "unlock_prompt": {
        "volume_id": "uuid:luks-vault-3",
        "object_path": "/org/freedesktop/UDisks2/block_devices/sdc1",
        "label": "BACKUP_VAULT",
        "device": "/dev/sdc1",
        "uuid": "e29f1a4b-6c30-4f9e-9a12-8b77cc30e111",
        "encryption_label": "LUKS2",
        "broker_secret": "BACKUP_VAULT_LUKS",
        "busy": False,
    },
}
print(json.dumps(snap, indent=1))
