"""Check that the installed desktop entry, AppStream component and icon agree."""

import argparse
import configparser
import stat
import sys
import xml.etree.ElementTree as ET
from pathlib import Path


def check(directory, installed_root):
    app = "isg-gui"
    component_id = "io.github.skywalkeramd.isg"
    desktop = directory / (app + ".desktop")
    icon = directory / (app + ".svg")
    metainfo = directory / (component_id + ".metainfo.xml")
    if installed_root:
        share = installed_root / "usr/share"
        desktop = share / "applications" / desktop.name
        icon = share / "icons/hicolor/scalable/apps" / icon.name
        metainfo = share / "metainfo" / metainfo.name
        binary = installed_root / "usr/bin" / app
        for path, mode in ((binary, 0o755), (desktop, 0o644), (icon, 0o644), (metainfo, 0o644)):
            actual = path.lstat().st_mode
            if not stat.S_ISREG(actual) or stat.S_IMODE(actual) != mode:
                raise ValueError("expected a regular {:04o} file at {}".format(mode, path))

    config = configparser.ConfigParser(interpolation=None, delimiters=("=",))
    config.optionxform = str
    with desktop.open(encoding="utf-8") as stream:
        config.read_file(stream)
    entry = config["Desktop Entry"]
    required = {"Type": "Application", "Exec": app, "Icon": icon.stem,
                "StartupWMClass": app, "Terminal": "false"}
    if any(entry.get(key) != value for key, value in required.items()):
        raise ValueError("wrong launch command, icon or application type in " + desktop.name)
    if config.sections() != ["Desktop Entry"] or entry.get("DBusActivatable", "false") != "false":
        raise ValueError("unexpected additional desktop launch route")

    info = ET.parse(str(metainfo)).getroot()
    if info.tag != "component" or info.get("type") != "desktop-application":
        raise ValueError("expected desktop-application in " + metainfo.name)
    fields = {
        "id": component_id,
        "name": entry["Name"],
        "launchable[@type='desktop-id']": desktop.name,
        "icon[@type='stock']": icon.stem,
        "provides/binary": app,
    }
    for field, value in fields.items():
        texts = [element.text for element in info.findall(field)
                 if "{http://www.w3.org/XML/1998/namespace}lang" not in element.attrib]
        if texts != [value]:
            raise ValueError("{} must contain {} in {}".format(field, value, metainfo.name))
    if len(info.findall("launchable")) != 1:
        raise ValueError("expected exactly one AppStream launch target")
    categories = {item.text for item in info.findall("categories/category")}
    if categories != set(filter(None, entry["Categories"].split(";"))):
        raise ValueError("desktop and AppStream categories differ")
    if ET.parse(str(icon)).getroot().tag != "{http://www.w3.org/2000/svg}svg":
        raise ValueError("expected an SVG icon in " + icon.name)
    print("Desktop entry {}, icon {} and AppStream component {} agree".format(
        desktop.name, icon.name, component_id))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", nargs="?", type=Path, default=Path(__file__).resolve().parent,
                        help="directory containing the source assets")
    parser.add_argument("--installed-root", type=Path, help="check a staged Linux installation")
    args = parser.parse_args()
    try:
        check(args.directory, args.installed_root)
    except (OSError, KeyError, ValueError, configparser.Error, ET.ParseError) as exc:
        sys.exit("Desktop metadata: {}".format(exc))
