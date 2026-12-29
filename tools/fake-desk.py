#!/usr/bin/env python3
"""A fake desk for tools/e2e.sh: BlueZ and UPower on the bus in
$DBUS_SYSTEM_BUS_ADDRESS, and Elgato Key Lights on local ports.

BlueZ has one adapter (with AgentManager1, SetDiscoveryFilter, StartDiscovery,
StopDiscovery, RemoveDevice), a connected mouse (with Battery1), and a paired
soundbar. `org.coupler.Test` on /test changes things from the outside:

    SetBattery(percent: d, state: u)   the mouse's UPower battery
    Forget(address: s)                 removes a device, like `bluetoothctl remove`
    AddNearby(addr, name, icon, rssi, mode)
        mode: "justworks", "confirm", "pin", "display"
    ProbeForeignAuth(addr: s)          calls RequestAuthorization on the active agent

    python3 tools/fake-desk.py --lights 18001 18002
Needs python-dbus and python-gobject. Prints "ready" when it owns both names.
"""

import argparse
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

PROPS = "org.freedesktop.DBus.Properties"
OM = "org.freedesktop.DBus.ObjectManager"


class Obj(dbus.service.Object):
    """An object with properties per interface, that signals their changes."""

    def __init__(self, bus, path, ifaces):
        super().__init__(bus, path)
        self.path = path
        self.ifaces = ifaces

    @dbus.service.method(PROPS, in_signature="s", out_signature="a{sv}")
    def GetAll(self, iface):
        return self.ifaces.get(iface, {})

    @dbus.service.method(PROPS, in_signature="ss", out_signature="v")
    def Get(self, iface, name):
        return self.ifaces[iface][name]

    @dbus.service.method(PROPS, in_signature="ssv")
    def Set(self, iface, name, val):
        self.set(iface, **{name: val})

    @dbus.service.signal(PROPS, signature="sa{sv}as")
    def PropertiesChanged(self, iface, changed, invalidated):
        pass

    def set(self, iface, **kv):
        self.ifaces[iface].update(kv)
        self.PropertiesChanged(iface, kv, [])


class Adapter(Obj):
    def __init__(self, bus, path, ifaces, state):
        super().__init__(bus, path, ifaces)
        self.state = state

    @dbus.service.method("org.bluez.Adapter1", in_signature="a{sv}")
    def SetDiscoveryFilter(self, flt):
        self.state["last_filter"] = dict(flt)

    @dbus.service.method("org.bluez.Adapter1")
    def StartDiscovery(self):
        self.set("org.bluez.Adapter1", Discovering=dbus.Boolean(True))

    @dbus.service.method("org.bluez.Adapter1")
    def StopDiscovery(self):
        self.set("org.bluez.Adapter1", Discovering=dbus.Boolean(False))

    @dbus.service.method("org.bluez.Adapter1", in_signature="o")
    def RemoveDevice(self, path):
        path = str(path)
        obj = self.state["objects"].pop(path, None)
        if obj is not None:
            self.state["root"].InterfacesRemoved(path, list(obj.ifaces))
            obj.remove_from_connection()


class AgentManager(dbus.service.Object):
    def __init__(self, bus, state):
        super().__init__(bus, "/org/bluez")
        self.state = state

    @dbus.service.method("org.bluez.AgentManager1", in_signature="os", sender_keyword="sender")
    def RegisterAgent(self, path, capability, sender=None):
        self.state["agent"] = (str(sender), str(path), str(capability))

    @dbus.service.method("org.bluez.AgentManager1", in_signature="o", sender_keyword="sender")
    def UnregisterAgent(self, path, sender=None):
        if self.state.get("agent") and self.state["agent"][1] == str(path):
            self.state["agent"] = None


class Device(Obj):
    def __init__(self, bus, path, ifaces, state, pair_mode="justworks"):
        super().__init__(bus, path, ifaces)
        self.state = state
        self.pair_mode = pair_mode

    @dbus.service.method("org.bluez.Device1")
    def Connect(self):
        self.set("org.bluez.Device1", Connected=dbus.Boolean(True))

    @dbus.service.method("org.bluez.Device1")
    def Disconnect(self):
        self.set("org.bluez.Device1", Connected=dbus.Boolean(False))

    @dbus.service.method("org.bluez.Device1")
    def CancelPairing(self):
        self.state["canceled"] = True

    @dbus.service.method(
        "org.bluez.Device1",
        async_callbacks=("reply_cb", "error_cb"),
        sender_keyword="sender",
    )
    def Pair(self, reply_cb, error_cb, sender=None):
        agent = self.state.get("agent")
        # Require same-connection routing (no default agent registered).
        if not agent or agent[0] != str(sender):
            error_cb(dbus.DBusException("agent not on caller connection", name="org.bluez.Error.AuthenticationRejected"))
            return
        agent_bus, agent_path, _cap = agent
        proxy = self.connection.get_object(agent_bus, agent_path)
        iface = dbus.Interface(proxy, "org.bluez.Agent1")

        def finish():
            self.set("org.bluez.Device1", Paired=dbus.Boolean(True))
            reply_cb()

        def fail(err):
            error_cb(dbus.DBusException(str(err), name="org.bluez.Error.AuthenticationRejected"))

        if self.pair_mode == "justworks":
            iface.RequestAuthorization(
                dbus.ObjectPath(self.path),
                reply_handler=finish,
                error_handler=fail,
            )
        elif self.pair_mode == "confirm":
            iface.RequestConfirmation(
                dbus.ObjectPath(self.path),
                dbus.UInt32(482910),
                reply_handler=finish,
                error_handler=fail,
            )
        elif self.pair_mode == "pin":
            def got_pin(pin):
                self.state["last_pin"] = str(pin)
                if str(pin) == "0000":
                    finish()
                else:
                    fail("wrong pin")
            iface.RequestPinCode(
                dbus.ObjectPath(self.path),
                reply_handler=got_pin,
                error_handler=fail,
            )
        elif self.pair_mode == "display":
            iface.DisplayPasskey(dbus.ObjectPath(self.path), dbus.UInt32(739418), dbus.UInt16(0))
            GLib.timeout_add(
                120,
                lambda: (
                    iface.DisplayPasskey(dbus.ObjectPath(self.path), dbus.UInt32(739418), dbus.UInt16(3)),
                    False,
                )[1],
            )
            GLib.timeout_add(300, lambda: (finish(), False)[1])
        else:
            finish()


class Root(dbus.service.Object):
    def __init__(self, bus, objects):
        super().__init__(bus, "/")
        self.objects = objects

    @dbus.service.method(OM, out_signature="a{oa{sa{sv}}}")
    def GetManagedObjects(self):
        return {o.path: o.ifaces for o in self.objects.values()}

    @dbus.service.signal(OM, signature="oa{sa{sv}}")
    def InterfacesAdded(self, path, ifaces):
        pass

    @dbus.service.signal(OM, signature="oas")
    def InterfacesRemoved(self, path, ifaces):
        pass


class UPower(dbus.service.Object):
    def __init__(self, bus, devices):
        super().__init__(bus, "/org/freedesktop/UPower")
        self.devices = devices

    @dbus.service.method("org.freedesktop.UPower", out_signature="ao")
    def EnumerateDevices(self):
        return [dbus.ObjectPath(d.path) for d in self.devices]


class Test(dbus.service.Object):
    def __init__(self, bus, battery, root, objects, state):
        super().__init__(bus, "/test")
        self.battery, self.root, self.objects, self.state = battery, root, objects, state

    @dbus.service.method("org.coupler.Test", in_signature="du")
    def SetBattery(self, percent, state):
        self.battery.set(
            "org.freedesktop.UPower.Device",
            Percentage=dbus.Double(percent),
            State=dbus.UInt32(state),
        )

    @dbus.service.method("org.coupler.Test", in_signature="s")
    def Forget(self, address):
        path = "/org/bluez/hci0/dev_" + address.replace(":", "_")
        obj = self.objects.pop(path)
        self.root.InterfacesRemoved(path, list(obj.ifaces))
        obj.remove_from_connection()

    @dbus.service.method("org.coupler.Test", in_signature="sssns")
    def AddNearby(self, addr, name, icon, rssi, mode):
        path, ifaces = device(addr, name, icon, False, paired=False, trusted=False, rssi=int(rssi))
        dev = Device(self.connection, path, ifaces, self.state, pair_mode=str(mode))
        self.objects[path] = dev
        self.root.InterfacesAdded(path, ifaces)

    @dbus.service.method("org.coupler.Test", in_signature="s", out_signature="s")
    def ProbeForeignAuth(self, addr):
        agent = self.state.get("agent")
        if not agent:
            return "no-agent"
        proxy = self.connection.get_object(agent[0], agent[1])
        iface = dbus.Interface(proxy, "org.bluez.Agent1")
        path = "/org/bluez/hci0/dev_" + addr.replace(":", "_")
        try:
            iface.RequestAuthorization(dbus.ObjectPath(path))
            return "accepted"
        except dbus.DBusException as e:
            return f"rejected:{e.get_dbus_name()}"

    @dbus.service.method("org.coupler.Test", out_signature="b")
    def HasDiscoveryFilter(self):
        return dbus.Boolean("last_filter" in self.state)


def device(addr, name, icon, connected, battery=None, paired=True, trusted=True, rssi=None):
    props = {
        "Address": addr,
        "Name": name,
        "Alias": name,
        "Paired": dbus.Boolean(paired),
        "Trusted": dbus.Boolean(trusted),
        "Connected": dbus.Boolean(connected),
    }
    if icon:
        props["Icon"] = icon
    if rssi is not None:
        props["RSSI"] = dbus.Int16(rssi)
    ifaces = {"org.bluez.Device1": props}
    if battery is not None:
        ifaces["org.bluez.Battery1"] = {"Percentage": dbus.Byte(battery)}
    return "/org/bluez/hci0/dev_" + addr.replace(":", "_"), ifaces


class Light(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def answer(self):
        body = json.dumps({"numberOfLights": 1, "lights": [self.server.state]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.answer()

    def do_PUT(self):
        n = int(self.headers.get("Content-Length", 0))
        got = json.loads(self.rfile.read(n))
        self.server.state.update(got["lights"][0])
        self.answer()


def serve_light(port):
    srv = ThreadingHTTPServer(("127.0.0.1", port), Light)
    srv.state = {"on": 0, "brightness": 20, "temperature": 200}
    threading.Thread(target=srv.serve_forever, daemon=True).start()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lights", type=int, nargs="*", default=[])
    args = ap.parse_args()
    for p in args.lights:
        serve_light(p)
    DBusGMainLoop(set_as_default=True)
    bus = dbus.bus.BusConnection(__import__("os").environ["DBUS_SYSTEM_BUS_ADDRESS"])
    objects = {}
    root = Root(bus, objects)
    state = {"objects": objects, "root": root, "agent": None}
    adapter = Adapter(
        bus,
        "/org/bluez/hci0",
        {"org.bluez.Adapter1": {"Powered": dbus.Boolean(True), "Discovering": dbus.Boolean(False)}},
        state,
    )
    objects[adapter.path] = adapter
    AgentManager(bus, state)
    for addr, name, icon, connected, battery in [
        ("DF:53:2C:74:9A:18", "MX Master 3S", "input-mouse", True, 85),
        ("7C:96:D2:1D:71:D0", "Razer Leviathan", "audio-card", False, None),
    ]:
        path, ifaces = device(addr, name, icon, connected, battery)
        objects[path] = Device(bus, path, ifaces, state)
    battery = Obj(
        bus,
        "/org/freedesktop/UPower/devices/battery_hidpp_battery_1",
        {
            "org.freedesktop.UPower.Device": {
                "NativePath": "hidpp_battery_1",
                "Serial": "df:53:2c:74:9a:18",
                "Model": "MX Master 3S",
                "Vendor": "Logitech",
                "Type": dbus.UInt32(5),
                "Percentage": dbus.Double(80.0),
                "State": dbus.UInt32(2),
                "IsPresent": dbus.Boolean(True),
                "PowerSupply": dbus.Boolean(False),
            }
        },
    )
    UPower(bus, [battery])
    Test(bus, battery, root, objects, state)
    bus.request_name("org.bluez")
    bus.request_name("org.freedesktop.UPower")
    print("ready", flush=True)
    GLib.MainLoop().run()


if __name__ == "__main__":
    sys.exit(main())
