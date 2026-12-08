"""Drive the real X11 window on a private Xvfb display at 1:1 scale."""
import ctypes as c
from collections import Counter
import json
import subprocess
import sys
import time
from types import SimpleNamespace

from gui_e2e import watchdog
from support import A, card, command, stop, until


# The fixture starts the app with --theme dark and WINIT_X11_SCALE_FACTOR=1.
DARK_HOVER_FILL = 0x30484E
DARK_PRESSED_FILL = 0x1F413D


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
        self.bind(self.x.XGetGeometry, c.c_int, c.c_void_p, c.c_ulong, c.POINTER(c.c_ulong),
                  c.POINTER(c.c_int), c.POINTER(c.c_int), *([c.POINTER(c.c_uint)] * 4))
        self.bind(self.x.XGetImage, c.c_void_p, c.c_void_p, c.c_ulong, c.c_int, c.c_int,
                  c.c_uint, c.c_uint, c.c_ulong, c.c_int)
        self.bind(self.x.XGetPixel, c.c_ulong, c.c_void_p, c.c_int, c.c_int)
        self.bind(self.x.XDestroyImage, c.c_int, c.c_void_p)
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

    def move(self, win, point):
        x, y, child = c.c_int(), c.c_int(), c.c_ulong()
        assert self.x.XTranslateCoordinates(self.display, win, self.root, *point,
                                            c.byref(x), c.byref(y), c.byref(child))
        assert self.test.XTestFakeMotionEvent(self.display, -1, x.value, y.value, 0)
        self.x.XSync(self.display, 0)

    def confirm_bounds(self, win):
        # The V/F header has one action on its second row. Read the enabled control
        # fill from the GPU selector on the same rendered frame. Disabled controls
        # are dimmed. Measuring the actual box also tolerates font and padding changes.
        root, wx, wy = c.c_ulong(), c.c_int(), c.c_int()
        width, height, border, depth = (c.c_uint() for _ in range(4))
        if not self.x.XGetGeometry(self.display, win, c.byref(root), c.byref(wx), c.byref(wy),
                                   *(c.byref(v) for v in (width, height, border, depth))):
            return None
        h = min(height.value, 120)
        if width.value < 400 or h < 40:
            return None
        image = self.x.XGetImage(self.display, win, 0, 0, width.value, h, 0xffffffff, 2)
        if not image:
            return None
        try:
            def pixel(x, y):
                return self.x.XGetPixel(image, x, y)
            edge = width.value - 2
            surface = pixel(edge, 1)
            bottom = next((y for y in range(2, h) if pixel(edge, y) != surface), None)
            if bottom is None:
                return None
            # The upper-row dropdown is wider than this sample of its interior.
            colors = Counter(pixel(x, y) for y in range(3, min(32, bottom))
                             for x in range(65, 175, 3))
            colors.pop(surface, None)
            if not colors:
                return None
            fill = colors.most_common(1)[0][0]
            rows = []
            for y in range(bottom // 2, bottom):
                xs = [x for x in range(1, 200) if pixel(x, y) == fill]
                if xs and xs[0] < 40 and xs[-1] < 198 and xs[-1] - xs[0] >= 45:
                    rows.append((xs[0], xs[-1], y))
            if len(rows) >= 10 and rows[-1][2] - rows[0][2] >= 14:
                return (min(row[0] for row in rows), rows[0][2],
                        max(row[1] for row in rows), rows[-1][2])
        finally:
            self.x.XDestroyImage(image)

    def button_fill(self, win, bounds):
        image = self.x.XGetImage(self.display, win, bounds[0] + 4, bounds[1] + 2,
                                 1, 1, 0xffffffff, 2)
        if image:
            try:
                return self.x.XGetPixel(image, 0, 0)
            finally:
                self.x.XDestroyImage(image)

    def hover(self, win, bounds):
        left, top, right, bottom = bounds
        self.move(win, ((left + right) // 2, (top + bottom) // 2))

    def click_hovered(self, win, bounds):
        # These are the hover and pressed fills of the explicitly selected dark
        # theme. Wait for a real paint between XTest edges, up to a normal click
        # duration. XSync alone only establishes that X11 received the event.
        if self.button_fill(win, bounds) != DARK_HOVER_FILL:
            return False
        assert self.test.XTestFakeButtonEvent(self.display, 1, 1, 0)
        self.x.XSync(self.display, 0)
        try:
            release = time.monotonic() + 0.35
            while self.button_fill(win, bounds) != DARK_PRESSED_FILL and time.monotonic() < release:
                time.sleep(0.01)
        finally:
            assert self.test.XTestFakeButtonEvent(self.display, 1, 0, 0)
            self.x.XSync(self.display, 0)
        return True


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
        # Poll the same small, device-validated watchdog RPC as the outer rig.
        # Retain the CLI's independent full status check on both sides of the click.
        target = SimpleNamespace(socket=socket)

        mouse.move(win, (2, 2))
        next_navigation = 0

        def rendered_confirm():
            nonlocal next_navigation
            bounds = mouse.confirm_bounds(win)
            if bounds:
                return bounds
            if time.monotonic() >= next_navigation:
                mouse.shortcut("f")
                next_navigation = time.monotonic() + 2
            time.sleep(0.2)

        deadline = time.monotonic() + 60
        bounds = until(rendered_confirm, "painted, enabled V/F Confirm button", timeout=60, live=app)
        mouse.hover(win, bounds)
        attempts = 0
        next_click = 0

        def confirmed():
            nonlocal attempts, next_click
            pending = watchdog(target)["transaction"]
            assert pending in (None, transaction), pending
            if pending is None:
                assert attempts > 0, "transaction disappeared before the native click"
                return True
            if time.monotonic() >= next_click and mouse.click_hovered(win, bounds):
                attempts += 1
                next_click = time.monotonic() + 2
            time.sleep(0.2)

        try:
            until(confirmed, "native Confirm daemon receipt",
                  timeout=max(0, deadline - time.monotonic()), live=app)
        except RuntimeError as error:
            raise RuntimeError("{}; button bounds {}, X11 clicks {}".format(error, bounds, attempts)) from error
        assert current()["pending_transaction"] is None

        def reset_when_ready():
            pending = watchdog(target)["transaction"]
            if pending:
                return pending
            # Confirmation invalidates the old status. The shortcut becomes enabled
            # once the GUI receives the fresh server-side watchdog and device snapshot.
            mouse.shortcut("r")
            time.sleep(0.8)
            return watchdog(target)["transaction"]

        reset = until(reset_when_ready, "native Ctrl+R default trial", timeout=45, live=app)
        print(json.dumps(dict(confirmed=transaction, confirm_bounds=bounds, clicks=attempts, reset_trial=reset)))
    finally:
        stop(app)
        mouse.x.XCloseDisplay(mouse.display)


if __name__ == "__main__":
    main()
