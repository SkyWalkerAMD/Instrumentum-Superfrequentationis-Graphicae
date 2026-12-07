"""Drive the real X11 window on a private Xvfb display at 1:1 scale."""
import ctypes as c
import json
import subprocess
import sys
import time

from support import A, card, command, stop, until


class Pointer:
    def __init__(self):
        self.x = c.CDLL("libX11.so.6")
        self.test = c.CDLL("libXtst.so.6")
        self.bind(self.x.XOpenDisplay, c.c_void_p, c.c_char_p)
        self.bind(self.x.XDefaultRootWindow, c.c_ulong, c.c_void_p)
        self.bind(self.x.XQueryTree, c.c_int, c.c_void_p, c.c_ulong,
                  c.POINTER(c.c_ulong), c.POINTER(c.c_ulong), c.POINTER(c.POINTER(c.c_ulong)),
                  c.POINTER(c.c_uint))
        self.bind(self.x.XFetchName, c.c_int, c.c_void_p, c.c_ulong, c.POINTER(c.c_char_p))
        self.bind(self.x.XFree, c.c_int, c.c_void_p)
        self.bind(self.x.XTranslateCoordinates, c.c_int, c.c_void_p, c.c_ulong, c.c_ulong,
                  c.c_int, c.c_int, c.POINTER(c.c_int), c.POINTER(c.c_int), c.POINTER(c.c_ulong))
        self.bind(self.x.XQueryPointer, c.c_int, c.c_void_p, c.c_ulong, c.POINTER(c.c_ulong),
                  c.POINTER(c.c_ulong), c.POINTER(c.c_int), c.POINTER(c.c_int), c.POINTER(c.c_int),
                  c.POINTER(c.c_int), c.POINTER(c.c_uint))
        self.bind(self.x.XSetInputFocus, c.c_int, c.c_void_p, c.c_ulong, c.c_int, c.c_ulong)
        self.bind(self.x.XKeysymToKeycode, c.c_uint, c.c_void_p, c.c_ulong)
        self.bind(self.x.XSync, c.c_int, c.c_void_p, c.c_int)
        self.bind(self.x.XCloseDisplay, c.c_int, c.c_void_p)
        self.bind(self.test.XTestFakeKeyEvent, c.c_int, c.c_void_p, c.c_uint, c.c_int, c.c_ulong)
        self.bind(self.test.XTestFakeMotionEvent, c.c_int, c.c_void_p, c.c_int, c.c_int, c.c_int, c.c_ulong)
        self.bind(self.test.XTestFakeButtonEvent, c.c_int, c.c_void_p, c.c_uint, c.c_int, c.c_ulong)
        self.display = self.x.XOpenDisplay(None)
        if not self.display:
            raise RuntimeError("cannot open private X11 display")
        self.root = self.x.XDefaultRootWindow(self.display)

    @staticmethod
    def bind(function, result, *args):
        function.restype = result
        function.argtypes = args

    def window(self):
        root, parent = c.c_ulong(), c.c_ulong()
        children, count = c.POINTER(c.c_ulong)(), c.c_uint()
        self.x.XQueryTree(self.display, self.root, c.byref(root), c.byref(parent),
                          c.byref(children), c.byref(count))
        try:
            for index in range(count.value):
                name = c.c_char_p()
                win = children[index]
                if self.x.XFetchName(self.display, win, c.byref(name)):
                    try:
                        if name.value == b"ISG GPU Control":
                            x, y, child = c.c_int(), c.c_int(), c.c_ulong()
                            self.x.XTranslateCoordinates(self.display, win, self.root, 50, 50,
                                                         c.byref(x), c.byref(y), c.byref(child))
                            self.test.XTestFakeMotionEvent(self.display, -1, x.value, y.value, 0)
                            coords = [c.c_int() for _ in range(4)]
                            mask = c.c_uint()
                            self.x.XQueryPointer(self.display, self.root, c.byref(root), c.byref(child),
                                                 *(c.byref(v) for v in coords), c.byref(mask))
                            if child.value == win:  # A named window can still be unmapped during GL startup.
                                return win
                    finally:
                        self.x.XFree(name)
        finally:
            if children:
                self.x.XFree(children)

    def shortcut(self, letter):
        control = self.x.XKeysymToKeycode(self.display, 0xffe3)  # Control_L
        key = self.x.XKeysymToKeycode(self.display, ord(letter))
        for code, pressed in ((control, 1), (key, 1), (key, 0), (control, 0)):
            self.test.XTestFakeKeyEvent(self.display, code, pressed, 0)
        self.x.XSync(self.display, 0)

    def confirm(self, win):
        x, y, child = c.c_int(), c.c_int(), c.c_ulong()
        # In the V/F view the pending-trial button starts the row below the role bar.
        assert self.x.XTranslateCoordinates(self.display, win, self.root, 50, 48,
                                            c.byref(x), c.byref(y), c.byref(child))
        self.test.XTestFakeMotionEvent(self.display, -1, x.value, y.value, 0)
        for pressed in (1, 0):
            self.test.XTestFakeButtonEvent(self.display, 1, pressed, 0)
        self.x.XSync(self.display, 0)


def main():
    binary, cli, socket, transaction = sys.argv[1:]
    mouse = Pointer()
    app = subprocess.Popen([binary, "--socket", socket, "--theme", "dark"],
                           stdout=sys.stderr, stderr=sys.stderr)
    try:
        win = until(mouse.window, "named native desktop window", timeout=60, live=app)
        mouse.x.XSetInputFocus(mouse.display, win, 2, 0)
        mouse.x.XSync(mouse.display, 0)

        def current():
            return card(json.loads(command([cli, "--socket", socket, "--json", "status", "--device", A])))

        assert current()["pending_transaction"] == transaction

        def click_confirm():
            mouse.shortcut("f")
            time.sleep(0.35)
            mouse.confirm(win)
            time.sleep(0.35)
            return current()["pending_transaction"] is None

        until(click_confirm, "native Confirm button and daemon receipt", timeout=60, live=app)

        def reset_when_ready():
            pending = current()["pending_transaction"]
            if pending:
                return pending
            # Confirmation invalidates the old status. The shortcut becomes enabled
            # once the GUI receives the fresh server-side watchdog and device snapshot.
            mouse.shortcut("r")
            time.sleep(0.8)
            return current()["pending_transaction"]

        reset = until(reset_when_ready, "native Ctrl+R default trial", timeout=45, live=app)
        print(json.dumps(dict(confirmed=transaction, reset_trial=reset)))
    finally:
        stop(app)
        mouse.x.XCloseDisplay(mouse.display)


if __name__ == "__main__":
    main()
