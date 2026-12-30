#!/usr/bin/env python3
"""Writes docs/assets/hero.svg: the README's animated hero.

A 14 second loop on the suite's desk, the same Tuesday afternoon every
Lamproom hero shows, under the real waybar. Coupler's lamp shows the mouse
at 85%. The headset is switched on at 22% and the lamp turns amber with it:
it is now the battery that runs out first. A click on the lamp opens the
drawer out of it: the mouse, the headset with its amber meter, and the
soundbar that is paired but not connected. Connect on the soundbar
connects it. The Lights tab shows the switch, the presets and both lights
off; a click on the camera preset turns them on. A click outside closes the
drawer.

The bar, the drawer's look and the desk come from dot-files' herokit
(docs/bar/herokit, beside this checkout; DOT_FILES=<dir> points elsewhere):
the bar is drawn from the real waybar config, the drawer's sizes and colors
from bar-anchor's look.css and palette.rs and from this repo's
crates/coupler-board/src/style.css. The drawer below is built widget for
widget the way crates/coupler-board/src/drawer.rs builds it, so the hero
and the drawer change together. dot-files' desktop tour runs the part above
the panel mark to show this drawer in its own hero.

Pure CSS animation inside the SVG, so GitHub plays it in an <img>. With
reduced motion it is a still of the open drawer with the headset low.

    python3 docs/assets/hero.py
"""

import os
import sys
from dataclasses import dataclass, replace
from pathlib import Path

sys.dont_write_bytecode = True  # leave no __pycache__ in dot-files
if "herokit" not in sys.modules:  # dot-files' build.py has it loaded already
    sys.path[:0] = [p for p in [os.environ.get("HEROKIT") or os.path.expanduser("~/Sites/herokit"), os.path.join(os.environ.get("DOT_FILES", os.path.expanduser("~/Sites/dot-files")), "docs/bar")] if os.path.isdir(p)]
import herokit as kit  # noqa: E402
from herokit.ui import Widget, decorate  # noqa: E402

APP = Path(__file__).resolve().parents[2]

# ---------------------------------------------------------------- the drawer
# crates/coupler-board/src/drawer.rs, widget for widget. The look is
# bar-anchor's with Coupler's own stylesheet on top, as the drawer loads it.

LOOK = kit.Look(app_css=APP / "crates/coupler-board/src/style.css")
DRAWER_W = 400  # drawer.width, as config.rs ships it
MAX_H = round(0.8 * 1080)  # drawer.max_height of the desk's 1080 px
# model.rs Kind::glyph and bar.rs.
MOUSE, HEADSET, SPEAKER, BULB, BULB_ON = "\U000f037d", "\U000f02ce", "\U000f00af", "\U000f0335", "\U000f06e8"
DOT = " \u00b7 "


@dataclass(frozen=True)
class Dev:
    """A device as the snapshot carries it, with the words drawer.rs makes
    of it (since() and via())."""
    id: str
    name: str
    glyph: str
    since: str  # "connected 3h", "not connected"
    via: str
    percent: int | None = None
    level: str = "quiet"  # Device::level: quiet, frost, amber, red
    bluetooth: bool = False  # has an address: Connect or Disconnect
    connected: bool = True
    busy: bool = False
    left: str = ""  # "18 days left": the forecast, and a charge-by day
    sidetone: int | None = None  # 0 to 128, with the EQ preset below it
    eq: str = ""


HEADSET_ON = Dev("hid", "Arctis Nova Pro", HEADSET, "connected just now", "base station", 22, "amber",
                 left="3 hours left", sidetone=64, eq="Focus")
MX = Dev("mx", "MX Master 3S", MOUSE, "connected 3h", "Bluetooth", 85, bluetooth=True, left="18 days left")
SOUNDBAR = Dev("bar", "Razer Leviathan", SPEAKER, "not connected", "Bluetooth", bluetooth=True, connected=False)
CONNECTING = replace(SOUNDBAR, busy=True)
SOUNDBAR_ON = replace(SOUNDBAR, since="connected just now", connected=True)


@dataclass(frozen=True)
class Light:
    name: str
    role: str
    level: int
    on: bool


@dataclass(frozen=True)
class Desk:
    """What the drawer shows: the tab, the devices or the lights."""
    tab: str
    devices: tuple = ()
    lights_on: bool = False
    lights: tuple = ()


PRESETS = (("camera", "key 36 \u00b7 fill 11 \u00b7 3205K"), ("evening", "key 14 \u00b7 fill 8 \u00b7 2905K"))
LIGHTS_OFF = (Light("Left light", "key", 36, False), Light("Right light", "fill", 11, False))
LIGHTS_ON = tuple(replace(lt, on=True) for lt in LIGHTS_OFF)

# Yard::merged() order: connected first, then mouse, keyboard, headset, other.
LOW = Desk("Devices", (MX, HEADSET_ON, SOUNDBAR))
ASKED = Desk("Devices", (MX, HEADSET_ON, CONNECTING))
JOINED = Desk("Devices", (MX, HEADSET_ON, SOUNDBAR_ON))
DARK = Desk("Lights", JOINED.devices, False, LIGHTS_OFF)
LIT = Desk("Lights", JOINED.devices, True, LIGHTS_ON)

# drawer.rs status_of(), and the header's tone and chip in render_header().
METER = {"red": "stop", "amber": "caution", "frost": "frost", "quiet": "go"}
TONE = {"red": ("stop", "nearly empty"), "amber": ("caution", "charge soon"), "frost": ("frost", "charging"),
        "quiet": ("idle", "all good")}
RANK = ["quiet", "frost", "amber", "red"]


class Slider(Widget):
    """bar-anchor's kit::slider: the trough, the filled part and the knob, as
    look.css draws them."""
    node = "scale"

    def __init__(self, value: float, **kw):
        super().__init__("k-slider", hexpand=True, valign="center", **kw)
        self.value = value

    def content_h(self, ctx, path, w):
        return ctx.look.style(*path, "slider").min_height

    def draw_content(self, ctx, path, x, y, w, h):
        trough = ctx.look.style(*path, "trough")
        th = trough.min_height
        ty = y + (h - th) / 2
        decorate(ctx, trough, x, ty, w, th)
        decorate(ctx, ctx.look.style(*path, "trough", "highlight"), x, ty, w * self.value, th)
        knob = ctx.look.style(*path, "trough", "slider")
        ctx.out.append(f'<circle cx="{x + w * self.value:.1f}" cy="{y + h / 2:.1f}" r="{knob.min_width / 2:g}" '
                       f'{knob.background.paint()}/>')


def headset_controls(d: Dev) -> list:
    """drawer.rs headset_controls()."""
    step = "off" if d.sidetone == 0 else "low" if d.sidetone <= 42 else "medium" if d.sidetone <= 85 else "high"
    seg = kit.HBox([kit.Button(kit.Label(p), "active" if p == d.eq else "")
                    for p in ("Flat", "Bass Boost", "Focus", "Smiley")], 2, "k-seg", valign="center")
    return [kit.HBox([kit.Label("Sidetone", "sub", valign="center"), Slider(d.sidetone / 128),
                      kit.Label(f"{d.sidetone}{DOT}{step}", "sub", valign="center")], 8),
            # The drawer's labels are both 8 characters wide.
            kit.HBox([kit.Label("EQ      ", "sub", valign="center"), seg], 8)]


def device_tile(d: Dev):
    """drawer.rs device_tile()."""
    cls = ["tile", "device"] + {"red": ["stop"], "amber": ["caution"]}.get(d.level, [])
    cls += [] if d.connected else ["away"]
    sub = [d.since] + ([d.via] if d.via else []) + ([d.left] if d.left else [])
    # The drawer wraps a long line; the kit's labels do not.
    lines = [sub] if len(sub) < 3 else [sub[:-1], sub[-1:]]
    text = kit.VBox([kit.Label(d.name, "name", ellipsize=True)] + [kit.Label(DOT.join(x), "sub") for x in lines], 2,
                    hexpand=True)
    top = [kit.Label(d.glyph, "glyph", valign="center"), text]
    if d.percent is not None:
        pct = ["percent"] + ({"red": ["stop"], "amber": ["caution"], "frost": ["frost"]}.get(d.level, []))
        top.append(kit.Label(f"{d.percent}%", pct, valign="center"))
    if d.bluetooth:
        words = {(True, False): "Connecting\u2026", (True, True): "Disconnecting\u2026",
                 (False, True): "Disconnect", (False, False): "Connect"}[(d.busy, d.connected)]
        top.append(kit.Button(kit.Label(words), "flat-chip", valign="center", spot=f"connect:{d.id}"))
    rows = [kit.HBox(top, 10)]
    if d.percent is not None:
        rows.append(kit.Meter(d.percent / 100, status=METER[d.level]))
    if d.sidetone is not None:
        rows += headset_controls(d)
    return kit.Box("v", rows, 6, cls, spot=f"dev:{d.id}")


def section(text: str):
    return kit.Label(text, ["section", "group"])


def devices(d: Desk) -> list:
    """drawer.rs build_devices()."""
    on = [x for x in d.devices if x.connected]
    off = [x for x in d.devices if not x.connected]
    out = []
    if on:
        out += [section("CONNECTED")] + [device_tile(x) for x in on]
    if off:
        out += [section("NOT CONNECTED")] + [device_tile(x) for x in off]
    return out


def lights(d: Desk) -> list:
    """drawer.rs build_lights()."""
    state = "On: camera" if d.lights_on else "Off"
    sub = "Turn them off" if d.lights_on else "Turn them on: camera"
    text = kit.VBox([kit.Label(state, "name"), kit.Label(f"2 of 2 answering{DOT}{sub}", "sub")], 2, hexpand=True)
    switch = kit.HBox([kit.Label(BULB_ON if d.lights_on else BULB, ["glyph", "bulb"]), text,
                       kit.Button(kit.Label("Off" if d.lights_on else "On"), "flat-chip", valign="center",
                                  spot="switch")],
                      10, ["tile", "switch"] + (["lit"] if d.lights_on else []))
    out = [switch, section("PRESETS")]
    for name, summary in PRESETS:
        active = d.lights_on and name == "camera"
        label = name + ("  \u00b7 default" if name == "camera" else "")
        row = [kit.VBox([kit.Label(label, "name"), kit.Label(summary, "sub")], 2, hexpand=True)]
        if active:
            row.append(kit.badge("on", "go"))
        out.append(kit.HBox(row, 10, ["tile", "preset"] + (["active"] if active else []), spot=f"preset:{name}"))
    out.append(section("LIGHTS"))
    for lt in d.lights:
        state = f"on{DOT}{lt.level}%{DOT}3205K" if lt.on else f"off{DOT}set to {lt.level}%{DOT}3205K"
        text = kit.VBox([kit.Label(f"{lt.name}  \u00b7 {lt.role}", "name"), kit.Label(state, "sub")], 2,
                        hexpand=True)
        out.append(kit.HBox([kit.Label(BULB_ON if lt.on else BULB, "glyph"), text], 10, ["tile", "light"]))
    return out


def panel(d: Desk) -> kit.Drawn:
    """Board::new() and render(): the header, the tabs, the list, the keys."""
    level = max((x.level for x in d.devices if x.connected), key=RANK.index)
    tone, chip = TONE[level]
    low = sum(1 for x in d.devices if x.connected and x.level in ("amber", "red"))
    connected = sum(1 for x in d.devices if x.connected)
    sub = f"{connected} devices" if connected != 1 else "1 device"
    sub += f"{DOT}{low} needs a charge" if low == 1 else (f"{DOT}{low} need a charge" if low else "")
    sub += f"{DOT}lights on" if d.lights_on else f"{DOT}lights off"
    lamp_dev = min((x for x in d.devices if x.connected and x.percent is not None), key=lambda x: x.percent)
    who = kit.VBox([kit.Label("COUPLER", "brand"), kit.Label(sub, "sub", ellipsize=True)], 0, hexpand=True,
                   valign="center")
    header = kit.HBox([kit.Label(lamp_dev.glyph, ["lamp", tone], valign="center"), who,
                       kit.Label(chip, ["chip", tone], valign="center")], 10, "header")
    tabs = kit.tabs([("Devices", low or None, level == "red"), "Drives", "Lights", "Pair", "Log"], d.tab)
    rows = devices(d) if d.tab == "Devices" else lights(d)
    keys = [("j/k", "move"), ("\u23ce", "connect" if d.tab == "Devices" else "set")]
    keys += [("i", "info"), ("p", "pair")] if d.tab == "Devices" else [("l", "lights")]
    keys += [("Esc", "")]
    body = [header, tabs, kit.VBox(rows, 6, "devices"), kit.footer(keys)]
    return kit.Panel(LOOK, "coupler", DRAWER_W, body, spacing=10, max_h=MAX_H).draw()


# Each look by name, for `preview.py --panel coupler low` in dot-files.
PANELS = {"low": lambda: panel(LOW), "joined": lambda: panel(JOINED), "dark": lambda: panel(DARK),
          "lit": lambda: panel(LIT)}


def draw_drawer(d: Desk):
    """One state of the drawer, for dot-files' tour: (svg, height, spots),
    spots as (x, y, w, h) in the drawer's own coordinates: dev:<id> (the
    device tiles), connect:<id> (their Connect or Disconnect), switch (the
    lights' On or Off), preset:<name>, and tab:devices, tab:lights and
    tab:log."""
    p = panel(d)
    return p.svg, p.h, p.spots


def center(spot):
    x, y, w, h = spot
    return x + w / 2, y + h / 2


# ---- end of the panel ----
# dot-files' bar hero (docs/bar/apps.py) runs everything above this line
# to draw the panel in its own tour, so keep the panel's code above it and
# the story below it.

from svgkit import Svg  # noqa: E402

T = 14.0  # loop seconds
HEADSET_IN = 1.0  # the headset is switched on, low
CLICK_LAMP, OPEN_AT = 2.4, 2.48
CLICK_CONNECT = 4.4
JOIN = 5.4  # BlueZ says the soundbar connected
CLICK_LIGHTS = 7.0
CLICK_CAMERA = 8.6
LIT_AT = CLICK_CAMERA + 0.2  # both lights answered the PUT
CLICK_OUT = 10.8
RESET = 13.2  # the desk goes back to how the loop starts
STILL = 3.4  # reduced motion: the drawer open, the headset low

ALT = (
    "A dark desktop under a floating Gantry bar of frosted pills. Coupler's battery gauge shows a mouse at 85 percent. "
    "The headset is switched on at 22 percent and the lamp turns amber with a headset and 22 percent: it is now "
    "the battery that runs out first. A click on the lamp opens the Coupler drawer out of it: 2 devices, 1 needs "
    "a charge, the lights off, and an amber Charge soon chip. Under Connected the MX Master 3S mouse at 85 percent "
    "over Bluetooth with Disconnect, and the Arctis Nova Pro headset at 22 percent with an amber meter and border, "
    "connected just now through its base station, its sidetone at medium and its EQ on Focus; under Not connected the Razer Leviathan soundbar with Connect. A "
    "click on Connect says Connecting, and the soundbar moves up among the connected devices. A click on the "
    "Lights tab shows the switch off, two answering, the camera and evening presets and both lights off; a "
    "click on the camera preset turns both lights on at 36 and 11 percent, lighting a warm Kelvin dot beside the gauge and marking the preset on. A "
    "click outside closes the drawer."
)

hero = kit.Hero(T, STILL, ALT, changes={
    "custom/tannoy": [(0.0, "stopped")],
    "custom/coupler": [(0.0, "ok"), (HEADSET_IN, "headset"), (LIT_AT, "headset-lit"), (RESET, "ok")],
})
svg: Svg = hero.svg

low, asked, joined, dark, lit = panel(LOW), panel(ASKED), panel(JOINED), panel(DARK), panel(LIT)
drawer = hero.panel("custom/coupler", [(0.0, low), (CLICK_CONNECT + 0.1, asked), (JOIN, joined),
                                       (CLICK_LIGHTS + 0.1, dark), (LIT_AT, lit)], OPEN_AT, CLICK_OUT + 0.05)
# The camera: the lamp and the tallest drawer above them.
tallest = max(d.h for d in (low, asked, joined, dark, lit))
bx, bw = hero.module("custom/coupler", LIT_AT)
hero.view(kit.frame(min(drawer.x, bx), drawer.bottom - tallest, max(drawer.x + DRAWER_W, bx + bw), 1080, margin=60))

hero.click(CLICK_LAMP, "custom/coupler")
hero.click(CLICK_CONNECT, drawer.point("connect:bar", CLICK_CONNECT))
hero.press(drawer, "connect:bar", CLICK_CONNECT)
hero.click(CLICK_LIGHTS, drawer.point("tab:lights", CLICK_LIGHTS))
hero.press(drawer, "tab:lights", CLICK_LIGHTS)
hero.click(CLICK_CAMERA, drawer.point("preset:camera", CLICK_CAMERA))
hero.press(drawer, "preset:camera", CLICK_CAMERA, rx=10)
hero.click(CLICK_OUT, (drawer.x - 120, drawer.bottom - tallest / 2))
hero.rest = hero.to_canvas((drawer.x - 160, drawer.bottom - tallest / 3), 0)

out = hero.render()
Path(__file__).with_name("hero.svg").write_text(out, encoding="utf-8")
print(f"wrote hero.svg ({len(out) // 1024} KB); drawer {DRAWER_W}x{low.h:.0f} at ({drawer.x:.0f}, "
      f"{drawer.bottom - low.h:.0f})")
