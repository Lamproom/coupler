# Coupler design

The spec. The README is the tour; this is what the code promises. Change it
in the same commit as the behavior.

## Pieces

- `coupler daemon` reads every source below, merges them into one list of
  devices (the **yard**), keeps the history and serves a Unix socket,
  `$XDG_RUNTIME_DIR/coupler/coupler.sock`, to everything else. A second
  daemon finds the lock (`daemon.lock`, flock) held and exits 75, which the
  systemd unit treats as success.
- `coupler-board` is one GTK4 layer-shell process holding the drawer
  (namespace `coupler`), anchored at the lamp you clicked by
  `bar_anchor::drawer`. The daemon starts it when the drawer is asked for
  and no board is listening.
- `coupler bar` is the waybar module: it subscribes to the socket and
  prints the daemon's lines. It starts the daemon if none is running.
- The CLI talks to the socket, except `coupler log`, which reads the
  history read-only and works with no daemon.
- Who starts the daemon: when `coupler.service` is enabled (or running),
  systemd owns it, and the bar and the CLI ask `systemctl --user start`
  (or `restart`, for one an upgrade replaced) instead of starting one, so
  the daemon never lives in a caller's cgroup. Without the unit they start
  it in its own session. `coupler watch` never starts one: other programs
  run it as their child, so it only waits for the socket.

`coupler-core` has the model, the yard (the merge), the source parsers,
the headset report parser, the Elgato wire format, the store, the bar line,
config and the socket protocol. It does no I/O of its own beyond the store's
file and the Elgato request helper, so every rule below has a test there.

## Sources

| Source | How Coupler hears it | Cost |
| --- | --- | --- |
| BlueZ (`org.bluez`, system bus) | `GetManagedObjects` at start, then `InterfacesAdded`, `InterfacesRemoved` and `PropertiesChanged` under `/org/bluez` | Nothing while nothing changes |
| UPower (`org.freedesktop.UPower`) | `EnumerateDevices` and `GetAll`, then `DeviceAdded`, `DeviceRemoved` and `PropertiesChanged` | Nothing while nothing changes |
| Arctis Nova Pro base station | hidraw, `/dev/hidraw*` with HID id `0003:00001038:000012E0` (or `12E5`), interface `input4` | One status request every `[headset] poll_seconds` (2) |
| Corsair MM700 RGB mat | hidraw, `/dev/hidraw*` with HID id `0003:00001B1C:00001B9B` (or `1BC9`), interface `input1` | Writes on change plus 20 s keepalive; waits on `/dev` inotify when absent |
| Elgato Cam Link 4K (V4L2) | `v4l2-ctl` on `/dev/video*` (skips metadata nodes with 0 controls) | Read on start, change, and `/dev` hotplug |
| Elgato Key Lights | HTTP, `GET` and `PUT /elgato/lights` on port 9123 | One request per light every `[lights] poll_seconds` (60), and right after any change Coupler makes |
| Switchyard peer (Steam Deck) | `[deck] command` (`yard peers --json`) | One command every `[deck] poll_seconds` (60) when `[deck] peer` is set; idle otherwise |

Signals are matched by the sender's unique name, and `NameOwnerChanged`
for `org.bluez` or `org.freedesktop.UPower` reloads that source, so a
restarted bluetoothd or upowerd is picked up without restarting Coupler.
When the system bus is unreachable the daemon retries every 5 seconds.

### Bluetooth

From `org.bluez.Device1` Coupler reads `Address`, `Alias` (else `Name`),
`Icon`, `Paired` (or `Bonded`), `Connected` and `Trusted`; from `org.bluez.Battery1`,
`Percentage`. Only paired devices are listed. The kind comes from `Icon`:
`input-mouse` and `input-tablet` are a mouse, `audio-headset` and `audio-headphones` a headset,
`input-keyboard` a keyboard, `input-gaming` a controller, anything else
other. Bluetooth is on while any adapter's `Adapter1.Powered` is, and a
device paired with two adapters is one entry, taken from the adapter it is
connected through.

BlueZ sends a new `RSSI` for every nearby device about once a second during
a scan. A change that is only signal waits up to a second and goes out with
the others, so a busy room is one redraw a second, not dozens.

Connect and Disconnect call `Device1.Connect` and `Device1.Disconnect` on
their own connection with a 30 second timeout, off the daemon's lock, and
the drawer shows the tile busy until BlueZ reports the result. Errors come
back in plain words ("it did not answer; is it on and in range?", "Bluetooth
is off") with BlueZ's own error after them.

### UPower

Only peripherals count: line power, the machine's own batteries and UPS,
the `DisplayDevice` aggregate and any device whose `PowerSupply` is true
are skipped. `State` 1 (charging) or 5 (pending charge) is charging. A
UPower device whose `Serial` is a Bluetooth address merges into that BlueZ
device; any other is listed as `upower:<serial>` (else its model, else its
native path).

### Merging

One physical device is one entry. For a Bluetooth device that UPower also
reports, the battery and charging come from UPower (it reads HID++ and
knows when it charges) and everything else from BlueZ. A disconnected
device has no battery: the old percent is history, not state. A UPower
device that vanishes (the mouse asleep) stays listed as not connected for
the rest of the session. A device you forget leaves the list at once and
does not come back as a UPower row; its last public line has
`"removed": true`.

The list is ordered connected first, then by kind (mouse, keyboard,
headset, controller, deck, other, lights), then by name. Each device carries
`since`: when it last connected or disconnected.

### The headset

The base station's interface `input4` takes a 2-byte request, `06 b0`, and
answers with a 64-byte report starting `06 b0`. Byte 15 is the headset's
status (`01` off or out of range, `02` charging on the cable, `08` on and
linked) and byte 6 the battery in eighths (0 to 8, shown as 0 to 100%).
Any report from the base counts: every reader of the node sees every
report, so another program's requests (`headsetcontrol`, say) answer for
Coupler too, and Coupler only asks when nothing came for `poll_seconds`.
Coupler is the one reader: Points takes the headset's state from
`coupler watch --json` and only asks the base itself (`headsetcontrol`,
at most every 10 seconds) while Coupler is not installed or its stream
has ended; headset-autoswitch.sh is retired. A reading that changes `connected` is confirmed with a
second request 150 ms later before it is published, so one odd report
never flips the lamp.

The headset can pair over Bluetooth too. `[headset] bluetooth` names its
address, and that BlueZ device folds into the headset: one entry, id
`hid:1038:12e0`. `connected` stays the base station's link, because that
is what other programs (Points) switch audio on: with only the Bluetooth
side up, sound through the base goes nowhere. The drawer says "Bluetooth
on", and the tile's Connect and Disconnect work the Bluetooth side. The
address is a config key rather than a name match: the base and BlueZ may
name it differently, and a second headset of the same model must not fold
in.

A base that stops answering (three asks in a row) says nothing about the
headset: it is listed as not connected, without a battery, until a report
comes. `[headset]` applies as soon as the config is saved; with
`enabled = false` nothing is read or asked.

Sidetone and the EQ preset are set by running `headsetcontrol -d
1038:<product> -o json -s LEVEL -p SLOT` (`tuning.rs`). It has a thread of
its own and one run at a time, with 5 seconds each. A change waits 200 ms for
a newer one (1 second at most), so a dragged slider is one write to the base
station's flash, and everyone who asked hears what was set. The report's
`actions` say whether it worked: `headsetcontrol` exits 0 either way. Nothing
runs unless the headset is on and linked.

Sidetone is 0 to 128 and the headset plays four steps of it: 0 off, 1 to 42
low, 43 to 85 medium, above that high. The EQ slots are the base station's
own: 0 flat, 1 bass boost, 2 focus, 3 smiley. The headset reports neither
back, so the store keeps what Coupler last set, and the snapshot has it as
the headset's `tuning` (`sidetone`, `eq`, each left out until it was set
once). A change made on the base station does not show. The base saves both,
so Coupler sets nothing at start or when the headset connects. Without
`headsetcontrol` on the daemon's `PATH` there is no `tuning`, the drawer
leaves the controls out and `coupler doctor` says why; Coupler looks again
each time the drawer opens.

No base station: the reader waits on inotify for `/dev` and starts when
one appears. A read error (the base unplugged) closes the node and goes
back to waiting. The headset is listed as `hid:1038:12e0` once a base has
been seen.

### Key lights

Each `[[light]]` is asked `GET /elgato/lights` at start, every
`poll_seconds`, and right after Coupler changes it. All lights are asked
in parallel with a 1.5 second timeout each. A light that does not answer is
listed as not connected and the bulb gets the `unreachable` class.

A preset sets each light to the level its role names (`key`, `fill`,
`back`) and the preset's mireds, and turns it on; a light whose role the preset does not name takes the
preset's `brightness`, or keeps its own level. Off sends `{"on":0}` only, so a light keeps
its levels for the next on. Toggle is off when any light is on, else the
default preset. The lights' `preset` in the snapshot is the first preset whose
levels and mireds match every lit light exactly, or none.

Coupler remembers the preset it last set (`applied`; at start, the one the
lights are found on). A lit light that no longer matches it (changed from
the Elgato app or its buttons) is `drift` in the snapshot, caught at the
next poll. The Lights tab shows it with **Save to PRESET**, which writes
the drifted lights' levels and mireds into that preset (`save_preset`),
and **Put back**, which applies the preset again. Writing the config
(`config_edit.rs`) uses `toml_edit`, so comments and order stay; a
symlinked config has the file it points at rewritten, and a result that
would not load is refused.

### Steam Deck (Switchyard peer)

When `[deck] peer` is configured (and `enabled = true`), Coupler runs
`[deck] command` (`yard peers --json`, 10 second timeout) every
`[deck] poll_seconds` (60) and on drawer open. `yard peers --json` exits 1
whenever any peer is down while still printing the JSON array, so exit 1 with
non-empty stdout is parsed like exit 0.

The peer appears as `yard:<peer>` with `kind: "deck"` and `via: "switchyard"`.
Only `state: "up"` counts as connected, reading `summary.health.battery` (or
top-level `health.battery` as fallback) with percent clamped to 0..100.
Switchyard keeps the last battery summary after a peer drops, so any other
state is listed disconnected with no battery or charging value. Without
`[deck] peer` set, Coupler does not spawn `yard`.

### Following Logbook, Layover, and Signal Box

A preset's `when` names triggers that put it on while they hold, and
`[lights] off_when` triggers that turn the lights off (`follow.rs`).
Coupler reads `logbook bar`'s subscription
(`$XDG_RUNTIME_DIR/logbook/logbook.sock`), Layover's `watch`
(`$XDG_RUNTIME_DIR/layover/daemon.sock`), and Signal Box's asks folder
(`$XDG_RUNTIME_DIR/broker/asks`, watched via inotify without polling) while
either the lights config names a trigger of theirs or `[mat]` has `enabled =
true` and `follow = true`. From Logbook's classes:
`logbook.recording`, `logbook.meeting`, `logbook.screen`,
`logbook.dictating`, `logbook.mic` (another app has the mic, a call) and
`logbook.on-air` (recording or a call). From Layover's state:
`layover.saver`, `layover.dark` and `layover.away` (either). From Signal Box:
`broker.asking` when an unexpired ask file belongs to a live process. An
unknown trigger is a config error.

### Corsair MM700 RGB doorway mat

`mm700.rs` speaks the Corsair V2 wired protocol (`0x08` header, 65-byte
hidraw packets with leading `0x00` report id, planar RGB order for Left,
Right, and Logo zones). Permission errors (`EACCES`) report
`permission_error` and back off without spinning; install
`packaging/udev/62-coupler-mm700.rules`.

When `[mat] follow = true`, trigger priority is: `[mat] off_when` (off,
`away`), live call/mic (crimson, with amber logo when `broker.asking` also
holds), attention (`broker.asking`, recording, screen share, or dictating ->
amber), manual/scene override, then idle frost blue (`open`). Per-zone
brightness trims (`left_brightness`, `right_brightness`, `logo_brightness`,
0 to 100 each) multiply with master `brightness`, and can be adjusted live
via `MatAction::ZoneBrightness` and `MatAction::Balance` (CLI `coupler mat
left|right|logo N` and `coupler mat balance L R [LOGO]|reset`). A `0x12`
keepalive refreshes every 20 seconds so the pad never reverts to its
hardware rainbow.

### Camera presets and desk scenes

`camera.rs` discovers V4L2 devices via `/sys/class/video4linux` and
`v4l2-ctl --list-ctrls-menus` (preferring Cam Link 4K `0fd9:0066` and
skipping metadata nodes with zero controls). Presets (`[[camera_preset]]`)
and direct edits apply via `v4l2-ctl --set-ctrl` off the lock and re-read
the hardware to confirm. An optional `[camera] default_preset` names a
`[[camera_preset]]` entry.

`scenes.rs` runs declarative `[[scene]]` entries from `config.toml` or an
optional sibling `rig.toml` across Coupler (`lights`, `mat`, `camera`,
`headset_sidetone`, `headset_eq`) and Points' socket (`output`, `input`,
`yeti_mute`, `scarlett_phantom`, `scarlett_direct_monitor`, `scarlett_air`,
and idempotent `agents_mute` on workspace 10). Each step records `ok` and
`detail` on the snapshot.

`off_when` wins over a preset's `when`. Coupler remembers the lights as
they were when the first trigger came (on and which preset, or off) and
puts them back when the last one ends; after `off_when` only with
`[lights] restore = true` (the default). Off already when away came means
nothing to put back.

Below the presets, **Tune** has a slider per role the lights have (and
`level` for a light without one) and one for the temperature. Dragging
shows the levels, the key to fill ratio (`3.3:1`) and the Kelvin, and a
warning within 8 mireds of any `[lights] bad_mireds`; 250 ms after the
last move it sends `light` with `{"custom": {...}}` (a preset with no
name), which sets each light by its role like a preset. The tab is not
rebuilt for 3 seconds after a move, so a drag is never cut off. **Save as
preset** writes the levels under the name in the box (`save_preset`).

## Pairing

The Pair tab turns discovery on while it is open (with `SetDiscoveryFilter`
setting `DuplicateData=false` and `Transport="auto"`, on its own system-bus
connection, since BlueZ stops discovery when that connection closes; at most
2 minutes). Discovery stops when the tab switches, the drawer closes, the
board disconnects, or pairing starts (so single-radio dongles like the
TP-Link UB500 do not scan and bond concurrently).

Named unpaired devices appear sorted by known desk kind and 5 dBm RSSI
bucket with a 2-second reorder hysteresis; unnamed devices collapse into a
toggleable drawer (`u`) with manufacturer hints when recognized. Kind falls
back through BlueZ `Icon`, BLE `Appearance`, BR/EDR `Class`, and `UUIDs`.

**Pair** registers Coupler's own `org.bluez.Agent1` (`KeyboardDisplay`) and
calls `Device1.Pair` on the **same** system-bus connection so BlueZ routes
interactive prompts to Coupler without taking over the default agent. Every
agent callback pins requests to the active target device path (except
`AuthorizeService`, which also permits already-trusted devices). Supported
flows:

- Just Works (`RequestAuthorization`): inline stage trail, zero modal popup.
- Numeric comparison (`RequestConfirmation`): caution tile with 6-digit code,
  30s countdown, bar lamp amber, and Telegraph toast when the drawer is hidden.
- Keyboard passkey (`DisplayPasskey`, `DisplayPinCode`): frost tile with
  per-digit slots driven live by BlueZ's `entered` counter and Cancel.
- PIN / passkey input (`RequestPinCode`, `RequestPasskey`): caution tile
  with entry box, quick chips (`0000`, `1234`), and 60s timeout.

After pairing succeeds, Coupler optionally sets `Trusted=true` (toggleable
before pairing), connects the device, and refreshes HCI diagnostics. Paired
Bluetooth devices have an inline Device Details card (click row or press `i`)
showing `CENTRAL` / `PERIPHERAL` HCI link role (via unprivileged
`AF_BLUETOOTH` `HCIGETCONNLIST` ioctl), transport, RSSI, advertised BlueZ
capability UUIDs, Connect/Disconnect, Trust toggle, atomic Re-pair, a
1200ms hold-to-forget guard, and per-device history. Audio routing stays in
Points.

An optional polkit rule (`packaging/polkit/50-coupler.rules`) lets active
local `wheel` users start `bt-dongle-watchdog.service` (replug a
firmware-stuck UB500) and `bt-force-central.service` (force classic links
back to `CENTRAL`) from the drawer. Each button shows only where its unit is
installed. Quiet escape-hatch links launch `blueman-manager`, or
`bluetoothctl` in a terminal, for OBEX, PAN, or raw CLI edge cases. The
terminal is `[drawer] terminal`, else `$TERMINAL`, else the first of kitty,
foot, alacritty, ghostty, wezterm, konsole, gnome-terminal and xterm that is
installed, with the window class `io.github.nathanielinman.Coupler.terminal`
where the terminal can set one. A `terminal` with arguments is run as
written, with the program after it.

## Socket protocol

Newline-delimited JSON over the socket, one request per connection except
`subscribe`. Requests carry `cmd`; replies carry `ok` and, on failure or
when there is something to say, `message`:

| `cmd` | Fields | Answer |
| --- | --- | --- |
| `ping` | | `ok` and the daemon's version |
| `snapshot` | | the whole snapshot |
| `subscribe` | `kind` (`board`, `bar`, `watch`), `lamp` for `bar` (`devices`, `lights`, `lights-on`, `lights-off`), `version` | a stream of lines |
| `toggle`, `show` | `anchor`, `session` | `ok` |
| `hide` | | `ok` |
| `light` | `action`: `on`, `off`, `toggle`, `{"preset":"NAME"}` or `{"custom":{"key":36,...}}` | `ok` and a `message` |
| `headset` | `action`: `{"sidetone":0..128}` or `{"eq":0..3}` | `ok` and a `message` with what was set, or why not |
| `connect`, `disconnect` | `id` (`bt:...`) | `ok` and a `message` once BlueZ answers |
| `discover` | `on` | `ok` once discovery is on (or off) |
| `pair` | `address`, `auto_trust` (default `true`) | `ok` once paired, optionally trusted, and connected (up to 100 s) |
| `cancel_pair` | | `ok` after cancelling active prompt and calling `CancelPairing` |
| `confirm` | `accept` | `ok` when a passkey confirmation was waiting |
| `submit_pin` | `value` (`string` or `null`) | `ok` when a PIN or passkey input was waiting |
| `set_trusted` | `id`, `trusted` | `ok` once `Device1.Trusted` is updated |
| `forget` | `id` | `ok` once `Adapter1.RemoveDevice` succeeds |
| `re_pair` | `id`, `auto_trust` (default `true`) | `ok` after remove, rediscover, pair, trust, and connect |
| `reset_adapter` | | `ok` once `bt-dongle-watchdog.service` starts (polkit) |
| `force_central` | | `ok` once `bt-force-central.service` starts (polkit) |
| `refresh_diagnostics` | | `ok` after refreshing HCI links and sysfs adapter health |
| `board_visible` | `open` | `ok` (gates Telegraph alerts for hidden passkey/PIN prompts) |
| `save_preset` | `preset`: `name` and any of `key`, `fill`, `back`, `brightness`, `mireds` | `ok` once config.toml is written |
| `open` | `view`, `session` | `ok` (opens Desk Rig Studio) |
| `mat` | `action`: `auto`, `off`, `{"color":{"r":..,"g":..,"b":..}}`, `{"brightness":0..100}` | `ok` and a `message` |
| `camera` | `action`: `{"preset":"NAME"}`, `{"set":{"control":"..","value":N}}`, `reset` | `ok` and a `message` |
| `scene` | `name` | `ok` and step summary (20 s timeout) |
| `save_scene` | `scene` | `ok` once `rig.toml` or `config.toml` is written |
| `delete_scene` | `name` | `ok` once removed |
| `save_camera_preset` | `preset` | `ok` once `rig.toml` or `config.toml` is written |
| `quit` | | `ok`, then the daemon exits |

A `bar` subscriber gets its waybar line at once and again only when it
changes. A `watch` subscriber gets each device's public JSON (the README's
contract) once, then one line per change; with `kind` `volume` in the CLI
it is each volume's. A `board` subscriber gets the
snapshot at once and after every change, plus `show`, `toggle`, `hide` and
`quit` events.

The public JSON (`coupler devices --json`, `coupler watch --json`) has
exactly `id`, `kind`, `name`, `connected`, `battery_percent`, `charging`
and `hours_left` (added in 0.4), and `removed: true` (0.7) only on the last
line of a device that is gone for good; `Device::public` and the
`public_shape` test hold it to that. `coupler volumes --json` and
`coupler watch --kind volume --json` have `id`, `label`, `device`, `uuid`,
`fs_type`, `mount_point`, `size_bytes`, `used_bytes`, `read_only`,
`encrypted`, `unlocked`, `state`, `blocker_count` and `removed`.
`coupler status --json` has `level`, `lamp` (a device), `low`, `connected`,
`bluetooth` (`null` when BlueZ is not running), `lights` (`configured`,
`reachable`, `on`, `preset`), `drives` (volumes), `flushing_drives` and
`drives_level` (0.7); the `public_drive_and_status_shapes` test holds both.
Fields may be added, never renamed or removed.

When its stream ends, `coupler watch --json` prints `{"daemon":"away"}`: a
line with no `id`, after which everything printed before it is out of date
until the daemon is back and every device is printed again.

The daemon checks that the socket at its path is still its own. If
something removed or replaced it, nobody can reach that daemon, so it exits
with 1 and systemd starts one that can be reached.

A program with a runtime folder of its own (`COUPLER_RUNTIME_DIR`, or an
`XDG_RUNTIME_DIR` that is not the session's) never reaches the installed
daemon. In the second case the CLI does not start one there either: it says
so, because a test of another app is not asking for a second daemon that
mounts drives. `coupler volumes`, `status` and `watch` never start one.

## The lamp

The devices lamp shows the connected device with the lowest battery that
is not charging; with none, the one that is charging; with none at all, the
Bluetooth glyph, crossed out while the adapter is off (class
`bluetooth-off`) or BlueZ or its adapter is missing (`bluetooth-missing`).
Its level:

| Level | When |
| --- | --- |
| `quiet` | every battery above `[battery] amber` |
| `frost` | the lamp's device is charging |
| `amber` | a connected device at or under `amber` (25), or with fewer than `amber_hours` (8) of use left at its own drain; a passkey or PIN waiting for you |
| `red` | a connected device at or under `red` (10) |

Any device at amber or red colors the lamp, even when the lamp shows
another. The devices lamp emits the battery value as `percentage` and shows
it beside the glyph when `[bar] show_percent = true` (the default). The
tooltip lists each connected device and its battery; it never holds anything
but device names and numbers. When the config names lights, the line also
has `lights_on` (`true` or `false`), for a bar that draws both on one lamp.

The drives lamp (`--drives`) shows the most urgent thing any drive is
doing. Its first class is the color and its second the state, which is also
`alt`: `red blocked`, `amber flushing`, `red error`, `amber locked` (also
held while the screen is locked), `frost mounted`, `quiet` for a drive that
is only plugged in, and empty text with none. The drawer's header chip says
the same when it is more urgent than any battery.

The lights lamp is a bulb, on or off. `--lights on` and `--lights off`
print empty text (waybar hides the module) unless the lights are in that
state, and every variant prints nothing when no light is configured.

## Store

SQLite in WAL mode at `~/.local/state/coupler/history.db`, migrated by
`user_version`:

- `devices`: id, kind, name, source, first and last seen.
- `readings`: a battery percent and charging, written when either changes
  and on each connect.
- `events`: `connected` or `disconnected`, written on each change except
  the first sight of a device after the daemon starts.
- `alerts` (version 2): the devices that sent their low-battery
  notification this discharge, and the percent they sent it at.
- `wear_reported` (version 3): the devices whose wear `wear_command` has
  reported.
- `tuning` (version 4): the sidetone and EQ preset last set on the headset.

Lights are not recorded. Rows older than `[history] keep_days` (400) are
pruned at start and once a day. The store has its own thread; the daemon
never waits on the disk. A history that cannot be opened (a newer version's
file, a damaged one, a full disk) does not stop Coupler: it logs why, leaves
the file alone and keeps this run's history in memory, and `coupler doctor`
warns.

## Time left

`forecast.rs` fits each device's drain from its readings over the last 8
weeks. A battery reports in steps (the MX Master 3S in 5%, the headset in
eighths), so only the moment a lower step first shows is exact. For each
discharge (readings up to a charge, or a rise with no charge seen) the fit
takes the time between its first and last step down and the percent
dropped between them; the drain is the sum of drops over the sum of
times, so long discharges weigh most and a discharge with one step adds
nothing. It needs 10% dropped over 24 hours of discharge before it says
anything.

The store thread refits a device whenever its battery or connection
changes, and every device at start, and hands the fit to the yard
(`set_drain`). The yard gives each connected, discharging device
`hours_left` (its percent over the drain). The drawer shows it with the
date it reaches `red` (`charge by Tue`, within a fortnight), the tooltip
with each device, and the lamp turns amber under `[battery] amber_hours`
and shows the device that runs out first.

A headset that is off all night drains over days but lasts hours on a call.
So the fit also counts only the time the device was connected
(`in_use_per_hour`, from the connects and disconnects in the store), and
`hours_in_use` from it is what the lamp, `amber_hours` and the call warning
use. The public `hours_left` stays the time by the clock.

## Wear

At start and once a day the store thread compares each device's first 60
days of the last 180 with its last 60 (`forecast::wear`): drain per day
(the time-left fit) and hours for a full charge (`charge_hours`: from the
first charging reading to the one that stops or reaches 100%, over the
percent gained). Both up by a fifth is wear: the device tile says
"battery wearing: drains N% faster", and `[battery] wear_command` runs
once per device (`wear_reported`, version 3 of the store), with `{name}`,
`{id}` and `{note}` (the numbers) filled in. Nate's config files a Waybill
task with it.

## Alerts

One notification per device per discharge (`alert.rs`), through
`org.freedesktop.Notifications` on the session bus (Telegraph). A device
alerts when it is connected, not charging and at the lamp's amber or red
(a low percent, or under `amber_hours` left); urgency is critical at red,
else normal. Then it stays quiet, through reconnects and restarts (the
`alerts` table), until it charges: seen charging, or back with a higher
percent than it alerted at. Reconnects never notify: they are in the
drawer's Log. `[battery] notify = false` stops the notifications but keeps
the bookkeeping, so turning them back on does not alert mid-discharge.

## Calls

Every `[calls] poll_minutes` (5) the daemon runs `[calls] command`
(`timetable agenda --days 2 --json`, 15 second timeout) and keeps the next
call (`calls.rs`): not all day, with a meeting link or kind, running or
starting within `lookahead_hours` (4). The yard warns for each device of
`[calls] kinds` (headset, mouse) that is connected, discharging and has
fewer hours of use left than until the call ends. A warning turns the lamp amber,
adds a line to the tooltip and to the top of the Devices tab, and sends one
notification per device per call (a call that moves is a new one, and a
notification that could not be sent is tried again at the next ask). A missing Timetable is logged once and
means no call.

## Config

`~/.config/coupler/config.toml` (`packaging/examples/config.toml` lists
every key). The daemon watches the file (and the directory a symlinked file
lives in) with inotify and applies a change at once. A file that does not
parse or validate is not applied: the daemon logs why and keeps the config
it had, and the drawer shows the problem. Validation: light and preset
names unique, roles `key`, `fill` or `back`, levels 1 to 100, mireds 143 to
344, `[lights] default` names a preset, `red` at most `amber`.

## Removable drives

Coupler watches `org.freedesktop.UDisks2` on the system bus for removable
drives, USB sticks, SD cards, and encrypted containers (`drives.rs`), retiring
`thunar-volman`. Mount paths follow system udev rules (`/media/<label>` when
`60-udisks2-media.rules` sets `UDISKS_FILESYSTEM_SHARED=1`). Drives present at
daemon start are tracked without auto-mounting.

- **Lock-screen guard (`lock_guard.rs`):** fail-closed 3-signal check using
  Layover's `lock.pid` (`flock` + `locked` line + live PID), live non-zombie
  `/proc` locker processes, and `org.freedesktop.login1.Session.LockedHint`
  (falling back to `User.Display` when `XDG_SESSION_ID` is unset). Nothing
  polls for the unlock: a running lock screen is followed by its process
  (`pidfd`, with a look once a minute as a backstop) and a bare `LockedHint`
  by its signal. Only a state that could not be read is retried, every 5 s.
  `[drives] while_locked` supports
  `hold` (default), `deny`, and `known-only` (note: UUIDs are trivially copied
  on cloned media, so `known-only` is convenience policy, not physical auth).
- **What counts as new:** a volume's id and its block device, so a clone of a
  stick you just pulled is a new drive. Plugging one in is a burst of
  signals: Coupler waits 50 ms and reads UDisks2 once for all of them, and
  ignores UDisks2's job objects.
- **Encrypted unlock:** prompts in a centered `Layer::Overlay` dialog
  (`unlock_dialog.rs`) with `PasswordEntry` undo disabled and raw-buffer
  overwrite, or invokes `broker exec <SECRET> --request --reason ... -- coupler
  _unlock-from-env` with cancellation and a 115 s child timeout. Passphrases
  use `SecretString` (redacted `Debug`, volatile drop zeroing).
- **Safe eject (`handles.rs`, `flush.rs`):** pre-checks `/proc` open handles
  by path and `st_dev` (catching mount namespaces). Blockers are verified via
  `pidfd_open` + rescan + `pidfd_send_signal`, refusing ambiguous multi-window
  PIDs unless forced. Flushes run `syncfs` on a worker thread, reporting honest
  bytes written, smoothed rate, and in-flight I/O without inventing global
  percentages. Eject checks all raw sibling blocks on the same `drive_path`
  or sharing the same UDisks2 `SiblingId` (including ignored/system partitions
  and multi-slot card readers), and that the volume itself is not mounted a
  second time (a bind mount, a btrfs subvolume), and announces "Safe to
  remove" only when clean and not lazy.

## Android phones

Coupler checks Android phone reachability using `adb` (preferring explicit
`[phones] adb`, then `$ANDROID_HOME/platform-tools/adb`,
`$ANDROID_SDK_ROOT/platform-tools/adb`, `~/Android/Sdk/platform-tools/adb`,
and finally `PATH`). Set `[phones] adb` to the actual `adb` executable, not a
wrapper script, because port-5037 ownership is verified via `/proc/<pid>/exe`.

- **Non-destructive port-5037 guard (`phones.rs`):** reads `/proc/net/tcp`
  and `/proc/net/tcp6` to find the process listening on TCP port `5037` and
  resolves its executable from `/proc/<pid>/exe`. When a different `adb`
  binary already owns port `5037`, Coupler records `adb_mismatch`, queries
  through the running binary so it never drops active wireless sessions or
  Appium runs, and offers `coupler phone restart-adb` (or a drawer button).
- **Canonical serial folding:** wireless mDNS names
  (`adb-<serial>-<suffix>._adb-tls-connect._tcp`) fold onto the same
  physical phone as a USB appearance with the same hardware serial (or
  `ro.serialno` for TCP `ip:port` targets). Ready wins over non-ready, USB
  wins over Wi-Fi on ties, and the mDNS endpoint is kept.
- **One-shot probe:** for each `device` target, Coupler runs a single
  `adb shell` command reading model, Android release/API, `ro.serialno`,
  battery/charging, and awake/locked/asleep screen state. Missing phones
  with `wireless = true` or `address` report a VPN/Wireless debugging hint.
- **Mirror:** `coupler phone mirror` (and the drawer's `Mirror` button)
  launches `scrcpy` inside a transient `systemd-run --user --scope` unit
  with `ADB` set to the active/preferred `adb` binary.
- **Exclusive leases:** `coupler phone claim`, `release`, and `run` hold
  in-memory leases keyed by `Phone::id` with optional TTL and holder PID.
  Each lease carries the phone's identity (`hardware_serial` once known and
  `phone_serial`), follows the physical phone across id or transport changes
  (including address-only `[[phone]]` entries moving between Wi-Fi and USB),
  rejects duplicate claims on the same device under another id, and keeps
  previous ids as release aliases so callers holding an older id can still
  release. Set `serial` on `[[phone]]` entries when known, because an
  address-only entry that starts `Missing` has no hardware serial yet and
  cannot be linked to an already-claimed USB row until it appears over Wi-Fi.
  Leases are cleared if the daemon restarts (tokens are seeded from
  the current epoch millisecond so stale guards cannot collide across restarts).
  A manual `claim --holder X` (without `--pid`) allows `phone run --holder X`
  to borrow the lease without overwriting its PID, token, or existing TTL;
  claims recorded with `--pid` stay exclusive to that PID. Background probes
  preserve leases; expired TTLs and dead/zombie PIDs are reaped on every
  refresh and before every claim.

## Drawer

A connected headset's card has a **Sidetone** slider (sent 250 ms after the
last move) and its four EQ presets. As on the Lights tab, the list is not
rebuilt for 3 seconds after a move. The wheel scrolls the list, never the
slider.

Tabs Devices, Drives, Lights, Pair and Log. Keys: `j`/`k` and the arrows move,
`Enter` activates the selected row (Connect or Disconnect a Bluetooth device,
open/mount/unlock a drive, apply a preset), `e` ejects and `u` unlocks a
selected drive, `l` toggles the lights, `Tab` and `1` to `5` switch tabs,
`Esc` closes. The Log tab reads the store directly, off the GTK thread: the
last 14 days, at most 200 rows.

## Later releases

0.1 recorded the history; 0.4 reads it (time left, alerts, wear) and
brings the lights, the calendar and pairing in.

- **0.12:** the Steam Deck's battery over its Switchyard peer link
  (`kind: "deck"`, id `yard:<peer>`, configured via `[deck] peer`).
  Controllers already come through UPower, which reads the kernel's
  `power_supply` class.
