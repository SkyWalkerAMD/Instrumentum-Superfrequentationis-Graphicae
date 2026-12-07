"""Small login1 implementation on the isolated bus supplied by the test."""
import os
import select
import sys

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

NAME = "org.freedesktop.login1"
PATH = "/org/freedesktop/login1"
MANAGER = NAME + ".Manager"
CONTROL = "org.isg.TestFixture"


class Login(dbus.service.Object):
    def __init__(self, name):
        super().__init__(name, PATH)
        self.preparing = False
        self.readers = []
        self.holds = 0

    @dbus.service.method(MANAGER, in_signature="ssss", out_signature="h")
    def Inhibit(self, what, who, why, mode):
        if (what, who, mode) != ("sleep", "isgd", "delay") or not why:
            raise dbus.DBusException("unexpected inhibitor request")
        reader, writer = os.pipe()
        self.readers.append(reader)
        self.holds += 1
        try:
            return dbus.types.UnixFd(writer)
        finally:
            os.close(writer)

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="ss", out_signature="v")
    def Get(self, interface, prop):
        if (interface, prop) != (MANAGER, "PreparingForSleep"):
            raise dbus.DBusException("unknown property")
        return dbus.Boolean(self.preparing)

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        return {"PreparingForSleep": dbus.Boolean(self.preparing)} if interface == MANAGER else {}

    @dbus.service.signal(MANAGER, signature="b")
    def PrepareForSleep(self, preparing):
        pass

    @dbus.service.method(CONTROL, in_signature="b", out_signature="")
    def SetPreparing(self, preparing):
        self.preparing = bool(preparing)
        self.PrepareForSleep(dbus.Boolean(preparing))

    @dbus.service.method(CONTROL, in_signature="", out_signature="uu")
    def Inhibitors(self):
        poll = select.poll()
        for fd in self.readers:
            poll.register(fd, select.POLLHUP)
        for fd, _ in poll.poll(0):
            self.readers.remove(fd)
            os.close(fd)
        return self.holds, len(self.readers)


if __name__ == "__main__":
    DBusGMainLoop(set_as_default=True)
    bus = dbus.bus.BusConnection(sys.argv[1])
    name = dbus.service.BusName(NAME, bus=bus, do_not_queue=True)
    service = Login(name)
    GLib.MainLoop().run()
