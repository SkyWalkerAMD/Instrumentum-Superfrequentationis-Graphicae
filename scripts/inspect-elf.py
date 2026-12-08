"""Check the native build record, DT_NEEDED, version needs and x86 GNU properties."""

import os
import re
import struct
import subprocess
import sys
from pathlib import Path


# GNU x86 psABI property types and instruction/extended-state bits possible on
# v2. The two older encodings occur with the linkers shipped on early EL8.
# FEATURE_1_AND (IBT/SHSTK compatibility) is not a minimum CPU requirement.
X86_PROPERTIES = {
    0xC0008002: ("needed", 0x03), 0xC0010002: ("used", 0x03),
    0xC0000001: ("compat ISA needed", 0x1FF), 0xC0000000: ("compat ISA used", 0x1FF),
    0xC0008000: ("compat2 ISA needed", 0x7F), 0xC0010000: ("compat2 ISA used", 0x7F),
    # x86, x87, MMX, XMM and FXSR. YMM, ZMM and XSAVE exceed v2.
    0xC0008001: ("register features needed", 0x4F), 0xC0010001: ("register features used", 0x4F),
}


def check_build(directory):
    record = {}
    for line in (directory / "BUILD-INFO").read_text().splitlines():
        key, value = line.split("=", 1)
        if key in record:
            raise ValueError("duplicate build field " + key)
        record[key] = value
    expected = {
        "format": "2",
        "os": "rocky",
        "glibc": "glibc 2.28",
        "target": "x86_64-unknown-linux-gnu",
        "source_date_epoch": "1796601600",
        "rustflags": "-Ctarget-cpu=x86-64-v2 -Clinker=/usr/bin/gcc -Clink-arg=-Wl,--build-id=sha1",
        "cflags": "-march=x86-64 -mtune=generic",
        "cxxflags": "-march=x86-64 -mtune=generic",
    }
    for key, value in expected.items():
        if record.get(key) != value:
            raise ValueError("unexpected build field {}={!r}".format(key, record.get(key)))
    if not re.fullmatch(r"8(?:\.\d+)*", record.get("os_version", "")):
        raise ValueError("missing Rocky 8 build version")
    if not re.fullmatch(r"[a-f0-9]{64}", record.get("cargo_lock_sha256", "")):
        raise ValueError("invalid Cargo.lock digest")
    if not re.fullmatch(r"[a-f0-9]{64}", record.get("rust_inputs_sha256", "")):
        raise ValueError("invalid Rust input digest")
    if not re.fullmatch(r"[a-f0-9]{64}", record.get("release_recipe_sha256", "")):
        raise ValueError("invalid release recipe digest")
    for key in ("rustc", "cargo", "gcc"):
        if not record.get(key):
            raise ValueError("missing toolchain field " + key)
    root = Path(__file__).resolve().parent.parent
    if any(os.path.lexists(str(root / item)) for item in ("Cargo.toml", "Cargo.lock", "crates")):
        # The binary-only RPM %prep staging directory has no workspace markers.
        from rust_inputs import release_recipe, workspace_hashes
        source, lock = workspace_hashes(root)
        if record["rust_inputs_sha256"] != source:
            raise ValueError("Rust input digest differs from source tree")
        if record["cargo_lock_sha256"] != lock:
            raise ValueError("Cargo.lock digest differs from source tree")
        if record["release_recipe_sha256"] != release_recipe(root):
            raise ValueError("release recipe digest differs from source tree")
        print("Verified Rust input digest " + source)
    else:
        print("Binary staging: Rust input digest recorded " + record["rust_inputs_sha256"])


def aligned(n, alignment):
    return (n + alignment - 1) & -alignment


def note_segments(path):
    """Read program headers; GNU properties can survive ELF section stripping."""
    with path.open("rb") as file:
        header = file.read(64)
        if header[:7] != b"\x7fELF\x02\x01\x01":
            raise ValueError("expected ELF64 little-endian")
        kind, machine = struct.unpack_from("<HH", header, 16)
        if kind not in (2, 3) or machine != 62:
            raise ValueError("expected an x86-64 executable or PIE")
        phoff = struct.unpack_from("<Q", header, 32)[0]
        phsize, count = struct.unpack_from("<HH", header, 54)
        length = os.fstat(file.fileno()).st_size
        if phsize != 56 or not count or count == 0xFFFF or phoff + phsize * count > length:
            raise ValueError("invalid program headers")
        file.seek(phoff)
        for ph in struct.iter_unpack("<IIQQQQQQ", file.read(phsize * count)):
            kind, _, offset, _, _, size, _, alignment = ph
            # PT_NOTE or PT_GNU_PROPERTY; some linkers point both at the same note.
            if kind not in (4, 0x6474E553):
                continue
            if offset + size > length or alignment not in (0, 1, 4, 8):
                raise ValueError("invalid note segment")
            file.seek(offset)
            yield file.read(size), max(alignment, 4)


def isa_properties(path):
    found = set()
    for data, alignment in note_segments(path):
        pos = 0
        while pos < len(data):
            if not any(data[pos:]):
                break  # linker alignment padding
            namesz, descsz, note_type = struct.unpack_from("<III", data, pos)
            name = data[pos + 12:pos + 12 + namesz]
            start = aligned(pos + 12 + namesz, alignment)
            end = start + descsz
            if end > len(data):
                raise ValueError("truncated ELF note")
            if name == b"GNU\0" and note_type == 5:
                prop = start
                while prop < end:
                    prop_type, size = struct.unpack_from("<II", data, prop)
                    value = prop + 8
                    if value + size > end:
                        raise ValueError("truncated GNU property")
                    # Read the actual bits even when the host readelf predates v3.
                    if prop_type in X86_PROPERTIES:
                        if size != 4:
                            raise ValueError("invalid x86 ISA property size")
                        label, allowed = X86_PROPERTIES[prop_type]
                        mask = struct.unpack_from("<I", data, value)[0]
                        if mask & ~allowed:
                            raise ValueError("x86 ISA property exceeds v2: {}=0x{:x}".format(label, mask))
                        found.add((label, mask))
                    prop = start + aligned(value + size - start, 8)
            pos = aligned(end, alignment)
    return sorted(found)


def readelf(option, path):
    return subprocess.check_output(
        ["readelf", "--wide", option, str(path)], universal_newlines=True,
        env=dict(os.environ, LC_ALL="C"),
    )


def check_binary(path):
    properties = isa_properties(path)
    interp = re.findall(r"Requesting program interpreter: ([^\]]+)", readelf("--program-headers", path))
    if interp != ["/lib64/ld-linux-x86-64.so.2"]:
        raise ValueError("unexpected interpreter {!r}".format(interp))
    dynamic = readelf("--dynamic", path)
    if re.search(r"\((?:RPATH|RUNPATH|RELR|VERDEF)\)", dynamic):
        raise ValueError("unexpected runtime search path, packed relocations or exported version table")
    libraries = set(re.findall(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", dynamic))
    # Keep a positive headless allowlist: this also excludes future GUI stacks.
    allowed = {"libc.so.6", "libgcc_s.so.1", "libdl.so.2", "libm.so.6",
               "libpthread.so.0", "librt.so.1", "ld-linux-x86-64.so.2"}
    if path.name == "isg-gui":
        allowed.update({"libX11.so.6", "libX11-xcb.so.1", "libXcursor.so.1", "libXi.so.6",
                        "libxcb.so.1", "libxkbcommon.so.0", "libxkbcommon-x11.so.0",
                        "libwayland-client.so.0", "libwayland-egl.so.1", "libGL.so.1",
                        "libEGL.so.1"})
    if "libc.so.6" not in libraries or libraries - allowed:
        raise ValueError("unexpected DT_NEEDED libraries {!r}".format(sorted(libraries)))
    sections = readelf("--version-info", path).split("Version needs section", 1)
    if len(sections) != 2:
        raise ValueError("missing ELF version needs")
    versions = []
    for name in re.findall(r"\bName:\s+(\S+)", sections[1]):
        if name.startswith("GCC_") and re.fullmatch(r"GCC_\d+(?:\.\d+)+", name):
            continue  # the Rocky 8 loader checks the baseline libgcc during construction
        match = re.fullmatch(r"GLIBC_(\d+(?:\.\d+)+)", name)
        if not match:
            raise ValueError("unexpected version need " + name)
        versions.append(tuple(int(part) for part in match.group(1).split(".")))
    if not versions or max(versions) > (2, 28):
        raise ValueError("required GLIBC versions outside ceiling 2.28: {!r}".format(versions))
    highest = ".".join(map(str, max(versions)))
    notes = ["{}=0x{:x}".format(kind, mask) for kind, mask in properties]
    if not any(kind in ("needed", "used") for kind, _ in properties):
        notes.append("no x86 ISA level property; verify on a v2 CPU")
    print("{}: GLIBC_{}; {}; {}".format(path.name, highest, ", ".join(sorted(libraries)), ", ".join(notes)))


if __name__ == "__main__":
    try:
        release = Path(sys.argv[1])
        check_build(release)
        for filename in ("isgd", "isgctl", "isg-sim", "isg-gui", "isg-compute-worker"):
            try:
                check_binary(release / filename)
            except (ValueError, struct.error) as exc:
                raise ValueError("{}: {}".format(filename, exc))
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        sys.exit("ELF gate: {}".format(exc))
