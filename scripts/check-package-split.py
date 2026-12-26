"""Check runtime dependencies and compute payload ownership before installation."""

import os
import re
import subprocess
import sys
import tarfile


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


def payload_members(kind, filename):
    if kind == "rpm":
        listing = query("rpm", "-qp", "--queryformat", "[%{FILENAMES}\\t%{FILEMODES:perms}\\n]", filename)
        items = (line.rsplit("\t", 1) for line in listing.splitlines())
        return {name: mode.startswith("-") for name, mode in items}
    with subprocess.Popen(["dpkg-deb", "--fsys-tarfile", filename], stdout=subprocess.PIPE) as reader:
        members = {}
        with tarfile.open(fileobj=reader.stdout, mode="r|") as archive:
            for item in archive:
                name = item.name[2:] if item.name.startswith("./") else item.name
                members["/" + name] = item.isfile()
        # Consume tar padding before waiting for dpkg-deb's decompressor.
        while reader.stdout.read(65536):
            pass
        if reader.wait():
            raise ValueError("cannot enumerate DEB payload: " + filename)
    return members


def verify_compute_files(kind, core_file, gui_file, require_video_dropin=False):
    core_files, gui_files = (payload_members(kind, package) for package in (core_file, gui_file))
    worker = "/usr/libexec/isg/isg-compute-worker"
    if not core_files.get(worker) or worker in gui_files:
        raise ValueError("the headless package must own the regular compute worker at " + worker)
    for unit in ("isg-compute.socket", "isg-compute@.service"):
        paths = {prefix + "/systemd/system/" + unit for prefix in ("/lib", "/usr/lib")}
        installed = paths.intersection(core_files)
        if len(installed) != 1 or not all(core_files[p] for p in installed) or paths.intersection(gui_files):
            raise ValueError("the headless package must own exactly one vendor unit named " + unit)
    if require_video_dropin:
        dropin = "/usr/share/isg/compute-video-group.conf"
        if not core_files.get(dropin) or dropin in gui_files:
            raise ValueError("the headless package must own the regular video-group drop-in at " + dropin)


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
    release = re.match(r"^(?:[0-9]+:)?([0-9]+)\.([0-9]+)\.", version)
    if not release:
        raise ValueError("unrecognized upstream package version: " + version)
    release_tuple = tuple(map(int, release.groups()))
    if release_tuple >= (0, 4):
        verify_compute_files(kind, core_file, gui_file, require_video_dropin=release_tuple >= (0, 5))
    print("isg {} dependency metadata: {}".format(version, ", ".join(dependencies)))
    print("isg-gui dependency metadata: " + requires.replace("\n", ", "))


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("usage: check-package-split.py deb|rpm CORE GUI")
    try:
        verify(*sys.argv[1:])
    except (ValueError, OSError, tarfile.TarError, subprocess.CalledProcessError) as exc:
        sys.exit("Package split: {}".format(exc))
