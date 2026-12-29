# Coupler

`docs/design.md` is the spec; the README is the tour. Read the spec section
for whatever you change.

## Crates

- `bar-anchor` is the shared [bar-anchor](https://github.com/Lamproom/bar-anchor)
  crate, pinned by tag in the root `Cargo.toml`. Change it there and move
  the tag; its `Anchor` JSON must stay identical across the apps.
- `coupler-core`: the model (`model.rs`), the yard (`yard.rs`: every
  source merged into one list of devices, and what changed), the source
  parsers (`sources.rs` for BlueZ and UPower properties, `headset.rs` for
  the base station's report, `elgato.rs` for the key lights' wire format and
  HTTP, `drives.rs` for UDisks2 removable volumes and honest flush math),
  the history (`store.rs`), the bar line, config, paths and the
  socket protocol. No D-Bus, no UI. A new rule about how devices merge or
  what the lamp shows belongs in `yard.rs` or `bar.rs` with a test.
- `coupler`: the daemon (`daemon.rs`: threads and the socket around the
  yard), the system bus (`dbus.rs` for zbus glue, `system.rs` for BlueZ and
  UPower, `drives.rs` for UDisks2, `lock_guard.rs` for fail-closed lock checks,
  `handles.rs` for `/proc` open-handle attribution and `pidfd` signaling,
  `flush.rs` for `syncfs` write progress), the headset reader (`hid.rs`),
  the lights thread (`lights.rs`), the CLI and the waybar module (one binary, `coupler`).
- `coupler-board`: the Linux GTK4 layer-shell drawer (`drawer.rs`,
  `drives_view.rs`, `unlock_dialog.rs`, `wrap_box.rs`). The
  drawer window, its placement next to the bar and the click outside are
  `bar_anchor::drawer`'s.

## Build and test

Run cargo under `lowprio` on this desktop, one build at a time:
`lowprio cargo build --workspace --locked`,
`lowprio cargo test --workspace --locked`,
`lowprio cargo clippy --workspace --all-targets -- -D warnings` and
`tools/e2e.sh` (the real daemon and CLI against a fake BlueZ, UPower and
two fake key lights from `tools/fake-desk.py`, on a private bus standing in
for the system bus; it needs `dbus-run-session` and python's `dbus` and
`gi`). CI runs all of them plus `cargo deny check` (`deny.toml`). Releases
go through bar-anchor's shared release workflow: a `build: X.Y.Z` commit
(the workspace version and the lock) with notes in
`docs/releases/X.Y.Z.md`, written for users, then the tag `vX.Y.Z`.
`.githooks/pre-push` is a verbatim copy of bar-anchor's `tools/pre-push`:
change it there and copy it back. Turn it on once per clone with
`git config core.hooksPath .githooks`.

To look at the drawer without a daemon:
`coupler-board --shot out.png snapshot.json [devices|lights|pair|log]` draws it
into a plain window and saves a PNG (`tools/sample.py` writes a snapshot);
`tools/shot.sh` does the same under GTK's broadway backend, with no
window on the desktop at all.
The window has the app id `io.github.nathanielinman.Coupler`: on Nate's
desktop put it on workspace 10 with a Hyprland window rule first, and turn
the rule off afterward.

## Isolation

The machine you work on runs an installed Coupler with real devices and
real lights. Point a dev daemon at private directories with
`COUPLER_CONFIG_DIR`, `COUPLER_STATE_DIR` and `COUPLER_RUNTIME_DIR`.
`COUPLER_NO_BOARD=1` keeps it from starting `coupler-board`,
`COUPLER_NO_CALENDAR=1` from asking Timetable for the agenda, and
`COUPLER_NO_SYSTEM=1` from reading the system bus and hidraw. A dev daemon
with a config that names the real lights will switch them; leave `[[light]]`
out unless that is the point. Never write to the installed daemon's
history.

## Rules

- No polling of anything that announces itself. BlueZ and UPower are
  signals only; the headset and the lights are the only timers, and both
  are config keys.
- One physical device is one entry with a stable id. A new source merges
  into the yard and never adds a second entry for a device already listed.
- The public JSON (`Device::public`: `coupler devices --json` and
  `coupler watch --json`) is a contract other apps read. Add fields, never
  rename or remove one; `public_shape` guards it.
- Nothing may stall the daemon's lock. Bluetooth connects, light requests
  and the store run on their own threads and report back through `update`.
- Names from devices are untrusted: `sources::clean` them, and escape them
  for waybar's Pango tooltips.

## When behavior changes

Update in the same commit:

- `docs/design.md` for a new source, config key, protocol message or rule.
- The README for anything a new user meets (CLI, keys, install, config,
  the public JSON).
- `packaging/man/coupler.1` and the three files in `packaging/completions`
  for a new command or flag (the `documented` test checks them).
- `docs/assets/hero.py` when the drawer or the lamp looks different, then
  rewrite `hero.svg` with
  `DOT_FILES=~/Sites/dot-files BAR_APPS=~/Sites python3 docs/assets/hero.py`
  (it draws with the dot-files tour's herokit; never edit the SVG by hand).

Commits are conventional, scoped by area: `core`, `yard`, `store`, `dbus`,
`hid`, `lights`, `daemon`, `cli`, `board`, `packaging`, `docs`, `ci`.

## Platforms

Linux only (`platforms` in `docs/assets/suite.toml`). BlueZ, UPower and
hidraw are Linux; there is no port planned.

## The installed copy

This desk runs the released package, `lamproom-coupler-bin` from
[Lamproom/pkgbuilds](https://github.com/Lamproom/pkgbuilds), in `/usr/bin`. After a
release is published:

```sh
gh workflow run update.yml -R Lamproom/pkgbuilds   # or wait up to two hours
paru -Sy --pkgbuilds && paru -S lamproom-coupler-bin
```

Never copy a build into `~/.local/bin`: a shell would find that one and the
bar the other. Test a build from `target/`, isolated as above.
