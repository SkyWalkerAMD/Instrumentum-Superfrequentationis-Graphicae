"""Check runtime and weak dependency metadata without installing either package."""

import os
import re
import subprocess
import sys


def query(*args):
    return subprocess.check_output(args, universal_newlines=True,
                                   env=dict(os.environ, LC_ALL="C")).strip()


def metadata(kind, filename):
    if kind == "deb":
        def field(name):
            return query("dpkg-deb", "-f", filename, name)
        dependencies = []
        for name in ("Depends", "Pre-Depends", "Recommends", "Suggests", "Enhances"):
            dependencies.extend(item.strip() for item in re.split(r"[,|]", field(name)) if item.strip())
        return field("Package"), field("Version"), field("Architecture"), dependencies, field("Depends")
    if kind == "rpm":
        def field(name):
            return query("rpm", "-qp", "--queryformat", name, filename)
        requires = query("rpm", "-qp", "--requires", filename)
        dependencies = requires.splitlines()
        for flag in ("--recommends", "--suggests", "--supplements", "--enhances"):
            dependencies.extend(query("rpm", "-qp", flag, filename).splitlines())
        return field("%{NAME}"), field("%{VERSION}-%{RELEASE}"), field("%{ARCH}"), dependencies, requires
    raise ValueError("expected deb or rpm")


# Check package names, soname capabilities and alternatives in rich dependencies.
# E.g. libGL.so.1()(64bit), libgl1, mesa-dri-drivers, Qt6Gui and libgtk-3-0.
GRAPHICS = re.compile(
    r"(?<![a-z0-9])(?:isg-gui|lib(?:x11|xcb|xkb|xcursor|xi\b|xi\d|xext|xrandr|xrender|"
    r"xfixes|xinerama|xcomposite|xdamage|xtst|egl|gl(?!ib)|opengl|wayland|"
    r"mesa|gtk|gdk|qt|vulkan|epoxy|drm)|xorg|xserver|xwayland|x11|xcb|xkbcommon|"
    r"wayland|mesa|opengl|egl|glx|gtk|gdk|qt[456-]|vulkan|hicolor-icon-theme)",
    re.IGNORECASE,
)


def verify(kind, core_file, gui_file):
    core, version, arch, dependencies, _ = metadata(kind, core_file)
    gui, gui_version, gui_arch, _, requires = metadata(kind, gui_file)
    expected_arch = {"deb": "amd64", "rpm": "x86_64"}[kind]
    if (core, gui, arch, gui_arch) != ("isg", "isg-gui", expected_arch, expected_arch) or version != gui_version:
        raise ValueError("expected a matching isg/isg-gui pair: {} {} {}, {} {} {}".format(
            core, version, arch, gui, gui_version, gui_arch))
    forbidden = [line for line in dependencies if GRAPHICS.search(line)]
    if forbidden:
        raise ValueError("graphics dependencies in headless package: " + ", ".join(forbidden))
    if kind == "deb":
        exact = "isg (= {})".format(version)
        direct = [line.strip() for line in requires.split(",")]
        expected = set("libx11-6 libx11-xcb1 libxcb1 libxcursor1 libxi6 libxkbcommon0 "
                       "libxkbcommon-x11-0 libwayland-client0 libwayland-egl1 libegl1 libgl1".split())
    else:
        exact = "isg(x86-64) = " + version
        direct = requires.splitlines()
        expected = {name + "()(64bit)" for name in
                    ("libX11.so.6", "libX11-xcb.so.1", "libxcb.so.1", "libXcursor.so.1", "libXi.so.6",
                     "libxkbcommon.so.0", "libxkbcommon-x11.so.0", "libwayland-client.so.0",
                     "libwayland-egl.so.1", "libEGL.so.1", "libGL.so.1")}
    if exact not in direct:
        raise ValueError("missing required same-version core dependency: " + exact)
    expected.add("hicolor-icon-theme")
    missing = expected - {line.split()[0] for line in direct if line}
    if missing:
        raise ValueError("missing desktop runtime dependencies: " + ", ".join(sorted(missing)))
    print("isg {} dependency metadata: {}".format(version, ", ".join(dependencies)))
    print("isg-gui dependency metadata: " + requires.replace("\n", ", "))


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("usage: check-package-split.py deb|rpm CORE GUI")
    try:
        verify(*sys.argv[1:])
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        sys.exit("Package split: {}".format(exc))
