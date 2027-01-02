<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/coupler-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/coupler-light.svg">
    <img alt="Coupler" src="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/coupler-dark.svg" height="48">
  </picture>
</p>

<p align="center">
  <img src="docs/assets/hero.svg" width="100%" alt="A dark desktop under a floating Gantry bar of frosted pills. Coupler's battery gauge shows a mouse at 85 percent. The headset is switched on at 22 percent and the lamp turns amber with a headset and 22 percent: it is now the battery that runs out first. A click on the lamp opens the Coupler drawer out of it: 2 devices, 1 needs a charge, the lights off, and an amber Charge soon chip. Under Connected the MX Master 3S mouse at 85 percent over Bluetooth with 18 days left and Disconnect, and the Arctis Nova Pro headset at 22 percent with 3 hours left, an amber meter and border, connected just now through its base station, its sidetone at medium and its EQ on Focus; under Not connected the Razer Leviathan soundbar with Connect. A click on Connect says Connecting, and the soundbar moves up among the connected devices. A click on the Lights tab shows the switch off, two answering, the camera and evening presets and both lights off; a click on the camera preset turns both lights on at 36 and 11 percent, lighting a warm Kelvin dot beside the gauge and marking the preset on. A click outside closes the drawer.">
</p>

<!-- docs -->
<p align="center"><a href="https://lamproom.github.io/coupler/"><b>Docs</b></a>: setup, every command and every config key, on one page.</p>
<!-- /docs -->

<p align="center">
  <b>Everything coupled to your desk, in one lamp.</b><br>
  Batteries, Bluetooth, USB drives and key lights for your bar: a lamp that<br>
  shows the battery that runs out first, and a drawer that opens out of it.
</p>

<p align="center">
  <a href="https://github.com/Lamproom/coupler/releases/latest"><img src="https://img.shields.io/github/v/release/Lamproom/coupler?color=88c0d0&amp;label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/Arch%20%2B%20Niri%20first-Linux%20%C2%B7%20Wayland-a3be8c" alt="Arch and Niri first; Linux with Wayland">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-b48ead" alt="MIT license"></a>
</p>

A coupler is what joins the cars of a train to each other. Coupler joins the
things plugged into, paired with and pointed at your desk:
[Telegraph](https://github.com/Lamproom/telegraph) tells you what happened,
[Tannoy](https://github.com/Lamproom/tannoy) what is playing, and Coupler
what is about to run flat.

## Why

My mouse battery, my headset, my Bluetooth and my key lights lived in three
shell scripts, a systemd loop, a Python tray icon and two copies of the same
waybar module. The mouse module globbed `hidpp_battery_*` every minute
because the index changes on every reconnect. The key light modules asked
the same light the same question every 60 seconds, twice. blueman-applet
held 119 MB of Python for a tray icon whose daily job was telling me the
mouse had woken up. And the headset loop asked the Arctis base station for
its status every two seconds, got the battery back each time and threw it
away. Coupler replaces all of that with one daemon.

- **A lamp for the battery that runs out first.** The lamp shows the
  connected device with the lowest battery that is not charging. It stays
  dim while everything is fine, turns amber at 25% and red at 10% (both
  yours to set), and frost while that device charges.
- **Time left from your own history.** Coupler fits each device's drain
  from weeks of its readings, so the drawer says "19 days left, charge by
  3 Jan" and the lamp turns amber when a battery won't last the day (under
  8 hours left), whatever its percent.
- **One notification per discharge.** When a battery turns amber, Coupler
  tells your notification server (Telegraph) once, and not again until the
  device has charged: no alert every morning when the mouse wakes up.
- **Batteries checked against your calendar.** Coupler reads
  [Timetable](https://github.com/Lamproom/timetable)'s next call and warns
  while there is still time to charge when the headset or the mouse won't
  last it.
- **The mouse costs nothing.** BlueZ and UPower announce every change on
  the system bus, so Coupler listens instead of polling. One mouse is one
  device, whichever of BlueZ or UPower saw it first.
- **The headset you could not see.** Coupler reads the Arctis Nova Pro's
  base station over hidraw, the same report the old loop threw away, so the
  headset's battery and whether it is on are in the lamp and the drawer. Its
  sidetone and EQ preset are on its card, and in `coupler headset`.
- **Key lights from one file.** Your presets live in one TOML file with
  the lights' addresses, and `coupler light camera` sets them. A right-click
  on the lamp turns the lights on to your default preset or off. Change a
  light from the Elgato app and the Lights tab notices: save its levels
  into the preset, or put the preset back. Or tune the key to fill ratio
  with the sliders in the Lights tab and save the result as a preset.
- **Lights that follow you.** A preset can come on while
  [Logbook](https://github.com/Lamproom/logbook) is on air, and the lights
  go off while [Layover](https://github.com/Lamproom/layover)'s saver or
  dark runs, then back as they were.
- **Pair and diagnose from the drawer.** Open **Pair** (or press `p` on
  Devices) to scan with RSSI sorting, class/UUID icons, and a collapsible
  unnamed BLE drawer; scan stops automatically when you close, switch tabs,
  or start pairing. Coupler handles Just Works, numeric comparison, live
  `DisplayPasskey` digit progress, and PIN/passkey input with auto-trust.
  Click any paired Bluetooth device (or press `i`) for link role
  (`CENTRAL`/`PERIPHERAL`), transport, RSSI, advertised BlueZ capabilities,
  Trust toggle, Re-pair, hold-to-forget, and per-device connect history.
  Audio routing stays in Points. Quiet links open
  `blueman-manager` or `bluetoothctl` for edge cases.
- **USB drives you can pull out safely.** A stick mounts when you plug it in
  (held while the screen is locked), and eject says which program holds a
  file open, shows the bytes still being written, and says "Safe to remove"
  only when it is. Encrypted drives unlock with a passphrase or a secret
  from Broker.
- **Doorway status mat and camera presets.** Coupler drives a Corsair MM700
  RGB mousepad over hidraw as an automatic doorway indicator (soft crimson
  on air, calm frost blue open/focus, warm amber recording or YubiKey touch
  waiting, crimson with amber logo when both hold, off when Layover is away)
  and adjusts Elgato Cam Link 4K / V4L2 controls and presets.
- **Declarative desk scenes.** Define `[[scene]]` entries in `config.toml`
  or a sibling `rig.toml` to coordinate key lights, MM700 RGB, headset
  sidetone/EQ, Cam Link 4K, and Points (output/input, Scarlett 48V, Direct
  Monitor, Air, Yeti X mute, and workspace-10 `agents_mute`) in one command.
- **Controllers and Steam Deck.** Wired and Bluetooth controllers come in
  through UPower (no duplicate reader), and an optional `[deck]` section
  reads a Steam Deck's battery from Switchyard (`yard peers --json`) as
  `kind: "deck"`.
- **Wear, from the same history.** When a battery drains a fifth faster
  and charges a fifth slower than it did months ago, the drawer says so and
  `[battery] wear_command` can file a task about it.
- **History from day one.** Every battery reading and every connect and
  disconnect goes into SQLite and stays for 400 days, so time left and wear
  have something to fit.

## What's in the drawer

A click on the lamp opens the drawer out of it, with the same look and keys
as every other drawer in the suite. **Devices** lists everything Coupler
knows, connected first: its battery and a meter, how long it has been
connected or when it was last seen, and Connect or Disconnect for a paired
Bluetooth device. A connected headset also has a sidetone slider and its
four EQ presets. **Drives** manages removable USB drives, SD cards, and
encrypted volumes via UDisks2 (auto-mount with lock-screen hold policy,
credential-broker or passphrase unlock, honest `syncfs` flush progress, and
`/proc` open-handle safe-eject diagnostics). **Lights** has the switch, your presets (a click applies
one), drift notices when a light changed outside Coupler, sliders to tune
key, fill and temperature live (with Save as preset), and each light's
level. **Pair** looks for nearby Bluetooth devices while open, pairs,
trusts and connects in one step, and shows a passkey to confirm in amber.
**Log** is the last 14 days of connects and disconnects.

Click **Open** in the drawer header (or press <kbd>Shift</kbd>+<kbd>O</kbd>,
or run `coupler open`) for **Desk Rig Studio**: four views covering attached
rig hardware and live doorway signals, declarative scene triggers and editor,
device inventory with battery drain history charts, and the 3-zone MM700 RGB
preview alongside Cam Link 4K V4L2 controls.

<kbd>j</kbd>/<kbd>k</kbd> or the arrows move, <kbd>Enter</kbd> connects or
disconnects the selected device, applies the selected preset or pairs a
device, <kbd>l</kbd> toggles the lights, <kbd>Tab</kbd> or <kbd>1</kbd>-<kbd>5</kbd>
switch tabs and <kbd>Esc</kbd> closes the drawer.

## Commands

```
coupler devices [--kind KIND] [--json]   every device (ls is the same)
coupler watch [--kind volume] [--json]   every device or volume, then a line per change
coupler volumes [--json]                 removable drives, SD cards, and encrypted volumes
coupler drive mount ID [--ro]            mount a removable volume under /media
coupler drive eject [ID] [--lazy] [--quick]
                                         flush, unmount, lock, and power off/eject
coupler drive unlock ID [--broker|--stdin]
                                         unlock an encrypted volume
coupler drive lock ID                    lock an unmounted encrypted volume
coupler drive handles ID [--json]        list processes holding a mount open
coupler light [on|off|toggle|PRESET]     the key lights (no argument: their state)
coupler headset [sidetone [LEVEL]|eq [PRESET]]
                                         the headset's sidetone and EQ preset
coupler mat [auto|off|crimson|frost|amber|#RRGGBB|brightness [ZONE] N|left|right|logo N|balance L R [LOGO]|reset] [--json]
                                         the Corsair MM700 RGB doorway mat
coupler camera [PRESET|reset|set CONTROL VALUE] [--json]
                                         V4L2 camera presets and controls
coupler scene [NAME|ls] [--json]         list or run declarative desk scenes
coupler open [--view VIEW]               open Desk Rig Studio (rig, scenes, devices, camera)
coupler connect DEVICE                   connect a paired Bluetooth device
coupler disconnect DEVICE                by id or any part of its name
coupler forget DEVICE                    remove a paired Bluetooth device
coupler trust DEVICE [on|off]            set Trusted on a paired device
coupler log [--since SPAN] [--limit N] [--json]
coupler status [--json]                  the lamp, low batteries, lights, and drives
coupler doctor [--json]                  check config, daemon, adapter health, lights, and udev
coupler toggle [--center] [--tab TAB]    open or close the drawer from the clicked lamp
coupler show [--center] [--tab TAB] | hide
coupler bar [--lights [on|off]|--drives] a waybar module (prints JSON lines)
coupler daemon                           run the daemon in the foreground
coupler restart                          restart the daemon and the drawer
```

`coupler light camera` is the one I use most. `coupler log --since 1d`
shows what connected and dropped overnight. SPAN is `45s`, `30m`, `2h`, `1d`
or `2w`.

`coupler headset sidetone 64` sets how much of your own voice you hear, 0
(off) to 128, and `coupler headset eq focus` picks one of the base station's
presets: `flat`, `bass`, `focus` or `smiley` (`0` to `3`). The Arctis Nova Pro
Wireless has four sidetone steps, so 1 to 42 is low, 43 to 85 medium and
anything above high. It can't report either setting back: with no value, both
commands print what Coupler last set, and a change made on the base station
itself doesn't show.

## For other programs

`coupler devices --json` and `coupler watch --json` are a contract: other
apps (Points routes audio by them) read these fields and nothing else, and
they only ever gain fields. `coupler ls --kind controller,deck` lists
controllers (via UPower) and a configured Steam Deck peer.

```sh
$ coupler devices --json
[{"id":"bt:df:53:2c:74:9a:18","kind":"mouse","name":"MX Master 3S","connected":true,"battery_percent":85,"charging":false,"hours_left":455.3},
 {"id":"hid:1038:12e0","kind":"headset","name":"Arctis Nova Pro","connected":false,"battery_percent":null,"charging":null,"hours_left":null}]
```

| Field | |
| --- | --- |
| `id` | Stable across restarts and reconnects: `bt:<address>` (lower case) for Bluetooth, `upower:<serial>` for a device only UPower knows, `hid:<vendor>:<product>` for the headset's base station, `yard:<peer>` for a Switchyard peer such as a Steam Deck (since 0.12), `light:<name>` for a key light. |
| `kind` | `mouse`, `headset`, `keyboard`, `controller`, `deck` (since 0.12), `lights` or `other`. |
| `name` | What to show a person. |
| `connected` | Paired and connected; for the headset, switched on and linked to its base; for a light, answering. |
| `battery_percent` | 0 to 100, or `null` when the device has no battery or is not connected. |
| `charging` | `true` or `false`, or `null` when the device does not say. |
| `removed` | `true` on a device's last line, once you forget it or it is gone for good; left out otherwise. Since 0.7. |
| `hours_left` | Hours until empty at the device's own drain, fit from its history (one decimal), or `null`: not connected, charging, or not enough history yet (10% dropped over a day of discharge). Since 0.4. |

`coupler devices --json` prints one array and exits. `coupler watch --json`
prints one object per line: every device once, then the device again each
time it connects, disconnects, is renamed or its battery or charging
changes, and runs until you stop it. A device seen for the first time gets
a line too. When the daemon goes away it prints `{"daemon":"away"}`, with no
`id`: forget what it said until every device comes again. `devices` starts the daemon if none is running (through
`systemctl --user start coupler.service` when the unit is enabled);
`watch` never does: it waits until the daemon is up, so a program that
runs it as a child never ends up holding the daemon.

The headset's `connected` flips within about 3 seconds of its power switch.
Coupler asks the base station for its status every 2 seconds
(`[headset] poll_seconds`) through `/dev/hidraw*`, one 2-byte write and a
64-byte read, and the base station's own reports in between count as
answers. That measured 0.3 seconds of CPU an hour (8 seconds a day),
where running `headsetcontrol` every 2 seconds cost about 21 minutes a
day.

## Install

**On Arch**, add [Lamproom/pkgbuilds](https://github.com/Lamproom/pkgbuilds#install) to your paru config once, then:

```sh
paru -Sy --pkgbuilds && paru -S lamproom-coupler-bin
systemctl --user enable --now coupler.service
```

Coupler runs on Linux with Wayland; the drawer needs a
compositor with layer shell (niri, Hyprland, sway). It reads BlueZ and
UPower on the system bus, so both should be running, and UDisks2 for the
drives. Elsewhere, grab a tarball from the
[releases](https://github.com/Lamproom/coupler/releases) (each one also
carries the man page, shell completions, the systemd unit and example
configs) or build from source:

```sh
# Arch: the drawer's libraries
sudo pacman -S --needed gtk4 gtk4-layer-shell

git clone https://github.com/Lamproom/coupler
cd coupler
cargo build --release
install -Dm755 target/release/coupler target/release/coupler-board -t ~/.local/bin/

mkdir -p ~/.config/systemd/user ~/.config/coupler
sed 's|^ExecStart=.*|ExecStart=%h/.local/bin/coupler daemon|' \
  packaging/systemd/coupler.service > ~/.config/systemd/user/coupler.service
cp packaging/examples/config.toml ~/.config/coupler/config.toml   # then set your lights
systemctl --user daemon-reload
systemctl --user enable --now coupler.service
coupler devices
```

The headset reader needs read and write access to the base station's
`/dev/hidraw*` node. On Arch, systemd's uaccess rule gives the seat user
that for every USB HID device, so there is nothing to set up; check with
`getfacl /dev/hidraw*`.

Sidetone and EQ need [`headsetcontrol`](https://github.com/Sapd/HeadsetControl)
(`sudo pacman -S headsetcontrol`; tested with 4.4). Without it the drawer
leaves them out and everything else works.

The two repair buttons for a TP-Link UB500 dongle need a polkit rule, which
the package puts in `/usr/share/doc/lamproom-coupler-bin/polkit/` rather
than turning on: it lets `wheel` start those two services without a password.
Copy it to `/etc/polkit-1/rules.d/` if you want them.

### Coming from blueman and waybar scripts

Swap your battery and key light modules for Coupler's (below) and remove
`blueman-applet` from your autostart. Keep blueman installed if you like
its manager for pairing; Coupler does not need it and does not mind it.
Any `lightson` style alias becomes `coupler light camera` (or whatever you
named the preset).

To go back: `systemctl --user disable --now coupler.service`, put the old
modules back in waybar and start `blueman-applet` again. Coupler leaves
BlueZ, UPower and the lights as it found them, and its history stays in
`~/.local/state/coupler/` for when you come back.

## Put it in your bar

```jsonc
"modules-right": ["custom/coupler", "..."],

"custom/coupler": {
  "exec": "coupler bar",
  "return-type": "json",
  "restart-interval": 5,
  "max-length": 28,
  "on-click": "coupler toggle",
  "on-click-right": "coupler light toggle",
  "tooltip": true
}
```

The devices lamp prints the device's glyph and battery, and a new line only
when something changes. Its class is `quiet`, `frost`, `amber` or `red`,
plus `charging`, `bluetooth-off`, and `bluetooth-missing` when BlueZ or its
adapter is not there. (If you built from source, write the full path,
`~/.local/bin/coupler`: a bar's `PATH` often lacks it.)

`coupler bar --drives` is a second lamp for removable drives, hidden while
none is plugged in; the example file has it.

The lights need no icon of their own: they are in the drawer and on a
right-click of the lamp. If you want one anyway, add a second module that
runs `coupler bar --lights`
([`packaging/examples/waybar-modules.jsonc`](packaging/examples/waybar-modules.jsonc)).
It prints a bulb with the class `on` or `off`, plus `unreachable`.
`--lights on` prints the bulb only while the lights are on and
`--lights off` only while they are off, so one module can sit in front
while they light the room and another in a drawer group while they don't.

[`packaging/examples/waybar-style.css`](packaging/examples/waybar-style.css)
has the colors from the hero.

## Config

`~/.config/coupler/config.toml`, and every key is optional.
[`packaging/examples/config.toml`](packaging/examples/config.toml) lists
them: the battery levels for amber and red, the headset reader, each key
light's address and role, the presets, how long the history keeps and the
drawer's size. The daemon rereads the file when it changes. A file it can't
read is not applied: the drawer says what is wrong and the daemon keeps the
config it had.

```toml
[lights]
default = "camera"

[[light]]
name = "left"
address = "192.168.1.90"
role = "key"     # off to the side

[[light]]
name = "right"
address = "192.168.1.91"
role = "fill"    # near the camera axis

[[preset]]
name = "camera"
key = 36
fill = 11
mireds = 312     # 3200K
```

Each light takes the level its role names in a preset (`key`, `fill` or
`back`) and the preset's color temperature. Coupler talks to Elgato Key
Lights over their local HTTP API on port 9123, at fixed addresses, so give
them DHCP reservations. For V4L2 cameras, `[camera] default_preset`
optionally names a `[[camera_preset]]` entry.

## Android phones

Coupler tracks Android phones reachable over USB or wireless `adb` (plus any
configured `[[phone]]` rows in `config.toml` or `rig.toml`, even when offline).
It prefers the Android SDK `adb` (`~/Android/Sdk/platform-tools/adb`) over
`/usr/bin/adb`, detects port-5037 mismatches without killing an active server,
and shows battery, screen state (`unlocked`, `locked`, `asleep`), action hints
(VPN, USB prompt, asleep screen), and a one-click `Mirror` button (`scrcpy`).

```sh
coupler phones --refresh --json
coupler phone mirror Pixel
coupler phone claim Pixel --holder job-a --ttl 10m
coupler phone run Pixel --holder job-a -- adb shell getprop ro.product.model
coupler phone release Pixel --holder job-a
coupler phone restart-adb
coupler watch --kind phone --json
```

Restyle every drawer in the suite in `~/.config/bar-anchor/style.css`, or
only Coupler's in `~/.config/coupler/style.css`.

Where things live: the history in `~/.local/state/coupler/history.db`, the
logs beside it, and the socket in `$XDG_RUNTIME_DIR/coupler/`.

[docs/design.md](docs/design.md) is the full spec: the sources, how devices
merge, the socket protocol, the store and the drives.

## License

MIT.
