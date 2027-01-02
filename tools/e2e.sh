#!/bin/bash
# End to end on a private bus: a fake BlueZ, UPower and two fake key lights
# (tools/fake-desk.py) against a real `coupler daemon`, then the CLI and the
# bar. Touches nothing of the desktop's: its own bus standing in for the
# system bus, its own directories, no drawer, and the headset reader off so
# it never opens a real hidraw node.
#
#   tools/e2e.sh [path/to/coupler]
set -euo pipefail

if [ -z "${COUPLER_E2E_INNER:-}" ]; then
    root=$(mktemp -d "${TMPDIR:-/tmp}/coupler-e2e.XXXXXX")
    trap 'rm -rf "$root"' EXIT
    cat > "$root/bus.conf" <<CONF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir=$root</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
CONF
    # Not exec: the trap above has to outlive the run to remove its directory.
    COUPLER_E2E_INNER="$root" dbus-run-session --config-file="$root/bus.conf" -- "$0" "$@"
    exit
fi

root=$COUPLER_E2E_INNER
here=$(cd "$(dirname "$0")" && pwd)
bin=${1:-$here/../target/debug/coupler}
# The private bus stands in for the system bus.
export DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS
export COUPLER_CONFIG_DIR=$root/config COUPLER_STATE_DIR=$root/state
export COUPLER_RUNTIME_DIR=$root/run COUPLER_NO_BOARD=1 COUPLER_NO_CALENDAR=1
unset WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE SWAYSOCK NIRI_SOCKET

fail() { echo "e2e: $*" >&2; exit 1; }
check() { printf '  %-62s' "$1"; }
ok() { echo ok; }
# Waits up to 3 seconds for a command to succeed.
until_ok() {
    for _ in $(seq 30); do
        if "$@" >/dev/null 2>&1; then return 0; fi
        sleep 0.1
    done
    "$@"
}
# The first line a bar module prints.
bar_line() { timeout 2 "$bin" bar "$@" | head -1 || true; }
test_call() {
    busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.bluez /test org.coupler.Test "$@"
}

left=$((20000 + RANDOM % 20000))
right=$((left + 1))
mkdir -p "$COUPLER_CONFIG_DIR"
cat > "$COUPLER_CONFIG_DIR/config.toml" <<CONF
[headset]
enabled = false

[mat]
enabled = false

[camera]
enabled = false

[phones]
enabled = false

[lights]
default = "camera"

[[light]]
name = "left"
address = "127.0.0.1"
port = $left
role = "key"

[[light]]
name = "right"
address = "127.0.0.1"
port = $right
role = "fill"

[[preset]]
name = "camera"
key = 36
fill = 11
mireds = 312
CONF

python3 "$here/fake-desk.py" --lights "$left" "$right" >"$root/desk.log" 2>&1 &
desk=$!
trap 'kill $desk $daemon ${watcher:-} 2>/dev/null || true' EXIT
until_ok grep -q ready "$root/desk.log" || fail "the fake desk did not start: $(cat "$root/desk.log")"

"$bin" daemon >"$root/daemon.log" 2>&1 &
daemon=$!
until_ok "$bin" status || fail "the daemon did not start: $(cat "$root/daemon.log")"

check "the mouse is one device, with UPower's battery"
until_ok sh -c "'$bin' devices --json | grep -q '\"battery_percent\": 80'" \
    || fail "$("$bin" devices --json)"
[ "$("$bin" devices --json | grep -c '"kind": "mouse"')" = 1 ] || fail "two mice"
"$bin" devices --json | python3 -c '
import json, sys
d = json.load(sys.stdin)
keys = {"id", "kind", "name", "connected", "battery_percent", "charging", "hours_left"}
assert all(set(x) == keys for x in d), d
m = next(x for x in d if x["kind"] == "mouse")
assert m == {"id": "bt:df:53:2c:74:9a:18", "kind": "mouse", "name": "MX Master 3S",
             "connected": True, "battery_percent": 80, "charging": False, "hours_left": None}, m
' || fail "the public JSON"
ok

check "devices --kind lists one kind"
"$bin" devices --kind lights | grep -q "Left light" || fail "$("$bin" devices --kind lights)"
"$bin" devices --kind lights | grep -q "MX Master" && fail "the mouse is not a light"
ok

check "the bar shows the mouse"
line=$(bar_line)
echo "$line" | grep -q '80%' || fail "$line"
echo "$line" | grep -q '"quiet"' || fail "$line"
ok

watch_out=$root/watch.out
"$bin" watch --json >"$watch_out" 2>&1 &
watcher=$!
until_ok grep -q Leviathan "$watch_out" || fail "watch printed nothing: $(cat "$watch_out")"

check "a UPower change reaches the bar and watch, amber when low"
test_call SetBattery du 20 2
until_ok sh -c "timeout 2 '$bin' bar | head -1 | grep -q '\"amber\"'" \
    || fail "$(bar_line)"
until_ok grep -q '"battery_percent":20' "$watch_out" || fail "$(cat "$watch_out")"
test_call SetBattery du 21 1
until_ok sh -c "timeout 2 '$bin' bar | head -1 | grep -q charging" \
    || fail "$(bar_line)"
ok

check "connect and disconnect through BlueZ"
"$bin" connect leviathan | grep -q "Razer Leviathan connected" || fail "connect"
until_ok grep -q '"name":"Razer Leviathan","connected":true' "$watch_out" \
    || fail "$(cat "$watch_out")"
"$bin" disconnect bt:7c:96:d2:1d:71:d0 >/dev/null || fail "disconnect"
"$bin" devices | grep "Razer" | grep -q "not connected" || fail "$("$bin" devices)"
out=$("$bin" connect "Left light" 2>&1 || true)
echo "$out" | grep -q "no Bluetooth device" || fail "a light is not Bluetooth: $out"
ok

check "the log has the connect and the disconnect"
until_ok sh -c "'$bin' log | grep -q disconnected"
"$bin" log --json | grep -q '"what": "connected"' || fail "$("$bin" log --json)"
ok

check "the lights answer, off"
until_ok sh -c "'$bin' light | grep -q 'lights off'" || fail "$("$bin" light)"
[ "$(bar_line --lights on | python3 -c 'import json,sys; print(json.load(sys.stdin)["text"])')" = "" ] \
    || fail "the lit lamp shows while off"
ok

check "toggle sets the camera preset on each light by role"
"$bin" light toggle | grep -q "lights camera" || fail "toggle"
curl -s "http://127.0.0.1:$left/elgato/lights" | grep -q '"brightness": 36' || fail "left"
curl -s "http://127.0.0.1:$right/elgato/lights" | grep -q '"brightness": 11' || fail "right"
curl -s "http://127.0.0.1:$right/elgato/lights" | grep -q '"temperature": 312' || fail "mireds"
"$bin" light | grep -q "lights on (camera)" || fail "$("$bin" light)"
bar_line --lights on | grep -q '"on"' || fail "the lit lamp: $(bar_line --lights on)"
ok

check "off, and an unknown preset is an error"
"$bin" light toggle | grep -q "lights off" || fail "toggle off"
curl -s "http://127.0.0.1:$left/elgato/lights" | grep -q '"on": 0' || fail "left still on"
out=$("$bin" light nosuch 2>&1 || true)
echo "$out" | grep -q "no preset called nosuch" || fail "unknown preset: $out"
ok

check "sidetone out of range and with no headset is refused"
out=$("$bin" headset sidetone 129 2>&1 || true)
echo "$out" | grep -q "sidetone is 0 to 128" || fail "129: $out"
out=$("$bin" headset sidetone 64 2>&1 || true)
echo "$out" | grep -q "no headset base station" || fail "no headset: $out"
ok

check "mat, camera, and scene CLI endpoints answer cleanly"
"$bin" mat --json | grep -q '"override_mode"' || fail "$("$bin" mat --json)"
"$bin" camera --json | grep -q '"present"' || fail "$("$bin" camera --json)"
"$bin" scene --json | grep -q '"scenes"' || fail "$("$bin" scene --json)"
out=$("$bin" scene nosuch 2>&1 || true)
echo "$out" | grep -q "no scene called nosuch" || fail "unknown scene: $out"
ok

check "forgetting a device takes it away"
test_call Forget s 7C:96:D2:1D:71:D0
until_ok sh -c "! '$bin' devices | grep -q Leviathan" || fail "$("$bin" devices)"
ok

check "discovery filter, RSSI ranking, and unnamed BLE split"
test_call AddNearby sssns -- AA:11:22:33:44:01 "Far Keys" input-keyboard -72 justworks
test_call AddNearby sssns -- AA:11:22:33:44:02 "Close Pad" input-gaming -42 confirm
test_call AddNearby sssns -- AA:11:22:33:44:03 "AA-11-22-33-44-03" "" -50 justworks
test_call AddNearby sssns -- AA:11:22:33:44:04 "Mini Speaker" audio-headset -60 pin
test_call AddNearby sssns -- AA:11:22:33:44:05 "K3 Pro" input-keyboard -55 display
python3 - "$COUPLER_RUNTIME_DIR/coupler.sock" <<'PY' || fail "discovery"
import json, socket, sys
def rpc(obj):
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(10)
    s.connect(sys.argv[1])
    s.sendall((json.dumps(obj) + "\n").encode())
    data = s.recv(65536).decode()
    s.close()
    return json.loads(data)
assert rpc({"cmd": "discover", "on": True})["ok"]
snap = rpc({"cmd": "snapshot"})["snapshot"]
assert snap["pairing"]["discovering"] is True
names = [n["name"] for n in snap["pairing"]["nearby"]]
assert names[0] == "Close Pad", names
unnamed = [n["address"] for n in snap["pairing"]["unnamed"]]
assert unnamed == ["AA:11:22:33:44:03"], unnamed
assert rpc({"cmd": "discover", "on": False})["ok"]
PY
test_call HasDiscoveryFilter | grep -q 'b true' || fail "SetDiscoveryFilter not called"
ok

check "single-conn Agent1: Just Works, confirm, PIN, display, and pinning"
python3 - "$COUPLER_RUNTIME_DIR/coupler.sock" "$DBUS_SESSION_BUS_ADDRESS" <<'PY' || fail "pairing flows"
import json, socket, subprocess, threading, time, sys
sock_path, bus_addr = sys.argv[1], sys.argv[2]
def rpc(obj, timeout=15):
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(timeout)
    s.connect(sock_path)
    s.sendall((json.dumps(obj) + "\n").encode())
    data = s.recv(65536).decode()
    s.close()
    return json.loads(data)

# 1. Just Works
res = rpc({"cmd": "pair", "address": "AA:11:22:33:44:01", "auto_trust": True})
assert res["ok"], res

# 2a. Cancel at confirm prompt produces clean cancel error and no error card
results = []
t = threading.Thread(target=lambda: results.append(rpc({"cmd": "pair", "address": "AA:11:22:33:44:02", "auto_trust": True})))
t.start()
for _ in range(40):
    c = rpc({"cmd": "snapshot"})["snapshot"]["pairing"].get("confirm")
    if c:
        break
    time.sleep(0.05)
else:
    raise AssertionError("confirm prompt never appeared for cancel test")
assert rpc({"cmd": "cancel_pair"})["ok"]
t.join(timeout=10)
assert results and not results[0]["ok"], results
assert "pairing cancelled" in results[0]["error"], results
assert rpc({"cmd": "snapshot"})["snapshot"]["pairing"].get("error") is None

# 2. Numeric Comparison + foreign-device pinning rejection
t = threading.Thread(target=lambda: results.append(rpc({"cmd": "pair", "address": "AA:11:22:33:44:02", "auto_trust": True})))
results = []
t.start()
for _ in range(40):
    c = rpc({"cmd": "snapshot"})["snapshot"]["pairing"].get("confirm")
    if c:
        assert c["passkey"] == "482910", c
        break
    time.sleep(0.05)
else:
    raise AssertionError("confirm prompt never appeared")
foreign = subprocess.check_output(["busctl", f"--address={bus_addr}", "call", "org.bluez", "/test", "org.coupler.Test", "ProbeForeignAuth", "s", "99:99:99:99:99:99"], text=True)
assert "rejected:" in foreign, foreign
assert rpc({"cmd": "confirm", "accept": True})["ok"]
t.join(timeout=10)
assert results and results[0]["ok"], results

# 3a. Cancel at PIN prompt produces clean cancel error and no error card
results = []
t = threading.Thread(target=lambda: results.append(rpc({"cmd": "pair", "address": "AA:11:22:33:44:04", "auto_trust": False})))
t.start()
for _ in range(40):
    p = rpc({"cmd": "snapshot"})["snapshot"]["pairing"].get("pin")
    if p:
        break
    time.sleep(0.05)
else:
    raise AssertionError("pin prompt never appeared for cancel test")
assert rpc({"cmd": "cancel_pair"})["ok"]
t.join(timeout=10)
assert results and not results[0]["ok"], results
assert "pairing cancelled" in results[0]["error"], results
assert rpc({"cmd": "snapshot"})["snapshot"]["pairing"].get("error") is None

# 3. PIN Entry
results = []
t = threading.Thread(target=lambda: results.append(rpc({"cmd": "pair", "address": "AA:11:22:33:44:04", "auto_trust": False})))
t.start()
for _ in range(40):
    p = rpc({"cmd": "snapshot"})["snapshot"]["pairing"].get("pin")
    if p:
        assert p["numeric_only"] is False, p
        break
    time.sleep(0.05)
else:
    raise AssertionError("pin prompt never appeared")
assert rpc({"cmd": "submit_pin", "value": "0000"})["ok"]
t.join(timeout=10)
assert results and results[0]["ok"], results

# 4. DisplayPasskey with live entered counter
results = []
t = threading.Thread(target=lambda: results.append(rpc({"cmd": "pair", "address": "AA:11:22:33:44:05", "auto_trust": True})))
t.start()
saw_entered = False
for _ in range(40):
    d = rpc({"cmd": "snapshot"})["snapshot"]["pairing"].get("display")
    if d and d.get("entered", 0) >= 3:
        saw_entered = True
        break
    time.sleep(0.05)
t.join(timeout=10)
assert saw_entered, "did not observe DisplayPasskey entered=3"
assert results and results[0]["ok"], results
PY
"$bin" trust "Mini Speaker" on | grep -q "trusted" || fail "trust CLI"
"$bin" forget "Close Pad" | grep -q "forgot Close Pad" || fail "forget CLI"
until_ok sh -c "! '$bin' devices | grep -q 'Close Pad'" || fail "$("$bin" devices)"
ok

check "a config change is picked up"
sed -i 's/^key = 36/key = 40/' "$COUPLER_CONFIG_DIR/config.toml"
until_ok sh -c "'$bin' light | grep -q 'key 40'" || fail "$("$bin" light)"
ok

check "deck peer reads battery and drops stale state when down"
cat > "$root/fake-yard.sh" <<SH
#!/bin/sh
cat "$root/peers.json"
exit "\$(cat "$root/peers.rc")"
SH
chmod +x "$root/fake-yard.sh"
cat > "$root/peers.json" <<JSON
[{"name":"deck","state":"up","health":null,"summary":{"health":{"battery":{"percent":42,"charging":true}}}}]
JSON
echo 0 > "$root/peers.rc"
cat >> "$COUPLER_CONFIG_DIR/config.toml" <<CONF

[deck]
peer = "deck"
command = ["$root/fake-yard.sh"]
poll_seconds = 1
CONF
until_ok sh -c "'$bin' ls --kind controller,deck --json | grep -q '\"battery_percent\": 42'" \
    || fail "$("$bin" ls --kind controller,deck --json)"
"$bin" ls --kind controller,deck --json | python3 -c '
import json, sys
d = json.load(sys.stdin)
keys = {"id", "kind", "name", "connected", "battery_percent", "charging", "hours_left"}
assert all(set(x) == keys for x in d), d
deck = next(x for x in d if x["id"] == "yard:deck")
assert deck == {"id": "yard:deck", "kind": "deck", "name": "Steam Deck",
                "connected": True, "battery_percent": 42, "charging": True, "hours_left": None}, deck
' || fail "deck up json"
cat > "$root/peers.json" <<JSON
[{"name":"deck","state":"down","health":null,"summary":{"health":{"battery":{"percent":99,"charging":true}}}}]
JSON
echo 1 > "$root/peers.rc"
until_ok sh -c "'$bin' devices --kind deck --json | grep -q '\"connected\": false'" \
    || fail "$("$bin" devices --kind deck --json)"
"$bin" devices --kind deck --json | python3 -c '
import json, sys
d = json.load(sys.stdin)
assert len(d) == 1, d
assert d[0] == {"id": "yard:deck", "kind": "deck", "name": "Steam Deck",
                "connected": False, "battery_percent": None, "charging": None, "hours_left": None}, d[0]
' || fail "deck down json"
ok

check "phones disabled reports enabled=false"
"$bin" phones --json | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["enabled"] is False, d' || fail "phones json"
ok

check "restart replaces the daemon"
kill "$watcher" 2>/dev/null || true
COUPLER_E2E_OLD=$daemon
"$bin" restart >/dev/null || fail "restart"
until_ok "$bin" status || fail "no daemon after restart"
! kill -0 "$COUPLER_E2E_OLD" 2>/dev/null || fail "the old daemon is still running"
python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(b"{\"cmd\":\"quit\"}\n"); s.recv(64)' \
    "$COUPLER_RUNTIME_DIR/coupler.sock"
ok

check "watch never starts a daemon"
until_ok sh -c "'$bin' status 2>&1 | grep -q 'not running'" || fail "daemon did not stop"
watch_err=$root/watch.err
timeout 2 "$bin" watch --json >"$root/watch2.out" 2>"$watch_err" || true
grep -q "waiting for the daemon" "$watch_err" || fail "watch stderr: $(cat "$watch_err")"
! "$bin" status >/dev/null 2>&1 || fail "watch spawned a daemon"
ok

echo "e2e: all good"
