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
        dev("hid:1038:12e0", "headset", "Arctis Nova Pro", True, 45, False, via="base-station", hours_left=5.6),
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
}
print(json.dumps(snap, indent=1))
