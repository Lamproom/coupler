#!/usr/bin/env python3
"""A fake desk for tools/e2e.sh: BlueZ and UPower on the bus in
$DBUS_SYSTEM_BUS_ADDRESS, and Elgato Key Lights on local ports.

BlueZ has one adapter, a connected mouse (with Battery1) and a paired
soundbar that connects when asked. UPower has the mouse's battery under its
Bluetooth address, like the real one. `org.coupler.Test` on /test changes
things from the outside:

    SetBattery(percent: d, state: u)   the mouse's UPower battery
    Forget(address: s)                 removes a device, like `bluetoothctl remove`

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

    @dbus.service.signal(PROPS, signature="sa{sv}as")
    def PropertiesChanged(self, iface, changed, invalidated):
        pass

    def set(self, iface, **kv):
        self.ifaces[iface].update(kv)
        self.PropertiesChanged(iface, kv, [])


class Device(Obj):
    @dbus.service.method("org.bluez.Device1")
    def Connect(self):
        self.set("org.bluez.Device1", Connected=dbus.Boolean(True))

    @dbus.service.method("org.bluez.Device1")
    def Disconnect(self):
        self.set("org.bluez.Device1", Connected=dbus.Boolean(False))


class Root(dbus.service.Object):
    def __init__(self, bus, objects):
        super().__init__(bus, "/")
        self.objects = objects

    @dbus.service.method(OM, out_signature="a{oa{sa{sv}}}")
    def GetManagedObjects(self):
        return {o.path: o.ifaces for o in self.objects.values()}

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
    def __init__(self, bus, battery, root, objects):
        super().__init__(bus, "/test")
        self.battery, self.root, self.objects = battery, root, objects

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


def device(addr, name, icon, connected, battery=None):
    ifaces = {
        "org.bluez.Device1": {
            "Address": addr,
            "Name": name,
            "Alias": name,
            "Icon": icon,
            "Paired": dbus.Boolean(True),
            "Trusted": dbus.Boolean(True),
            "Connected": dbus.Boolean(connected),
        }
    }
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
    adapter = Obj(bus, "/org/bluez/hci0", {"org.bluez.Adapter1": {"Powered": dbus.Boolean(True)}})
    objects[adapter.path] = adapter
    for addr, name, icon, connected, battery in [
        ("DF:53:2C:74:9A:18", "MX Master 3S", "input-mouse", True, 85),
        ("7C:96:D2:1D:71:D0", "Razer Leviathan", "audio-card", False, None),
    ]:
        path, ifaces = device(addr, name, icon, connected, battery)
        objects[path] = Device(bus, path, ifaces)
    root = Root(bus, objects)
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
    Test(bus, battery, root, objects)
    bus.request_name("org.bluez")
    bus.request_name("org.freedesktop.UPower")
    print("ready", flush=True)
    GLib.MainLoop().run()


if __name__ == "__main__":
    sys.exit(main())
