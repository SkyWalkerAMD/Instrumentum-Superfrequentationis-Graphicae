"""Exercise the release gate against damaged copies of the real release bundle."""

import hashlib
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path


def checksums(directory):
    with (directory / "SHA256SUMS").open("w") as output:
        for name in ("isgd", "isgctl", "isg-sim", "isg-gui", "isg-compute-worker", "BUILD-INFO"):
            digest = hashlib.sha256((directory / name).read_bytes()).hexdigest()
            print("{}  {}".format(digest, name), file=output)


def must_reject(directory, reason):
    checker = Path(__file__).resolve().with_name("check-elf.sh")
    run = subprocess.run(["bash", str(checker), str(directory)], stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, universal_newlines=True)
    if run.returncode == 0 or reason not in run.stdout:
        raise RuntimeError("expected rejection {!r}:\n{}".format(reason, run.stdout))
    print("Rejected: " + reason)


def add_v3_note(path):
    data = bytearray(path.read_bytes())
    phoff = struct.unpack_from("<Q", data, 32)[0]
    stride, count = struct.unpack_from("<HH", data, 54)
    # Repurpose PT_GNU_STACK in this copy to expose a real PT_NOTE. Old EL8
    # linkers need not know the newer -z x86-64-v3 option to exercise the gate.
    note = struct.pack("<III4sIII4x", 4, 16, 5, b"GNU\0", 0xC0008002, 4, 4)
    for offset in range(phoff, phoff + stride * count, stride):
        if struct.unpack_from("<I", data, offset)[0] == 0x6474E551:
            data.extend(bytes(-len(data) % 8))
            struct.pack_into("<IIQQQQQQ", data, offset, 4, 4, len(data), 0, 0, len(note), len(note), 8)
            data.extend(note)
            path.write_bytes(data)
            return
    raise RuntimeError("expected GNU_STACK in the release ELF")


if __name__ == "__main__":
    source = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp) / "release"
        shutil.copytree(str(source), str(directory))
        worker = directory / "isg-compute-worker"
        worker.unlink()
        must_reject(directory, "Missing executable release file: isg-compute-worker")
        shutil.copy2(str(source / worker.name), str(worker))
        with (directory / "isgd").open("ab") as binary:
            binary.write(b"changed")
        must_reject(directory, "SHA256SUMS")
        shutil.copy2(str(source / "isgd"), str(directory / "isgd"))

        binary = directory / "isg-gui"
        versions = subprocess.check_output(["readelf", "--wide", "--version-info", str(binary)],
                                           env=dict(os.environ, LC_ALL="C"))
        name = re.search(rb"Name: (GLIBC_2\.\d+(?:\.\d+)*)\s", versions).group(1)
        binary.write_bytes(binary.read_bytes().replace(name + b"\0", name.replace(b"_2.", b"_9.", 1) + b"\0"))
        checksums(directory)
        must_reject(directory, "required GLIBC versions outside ceiling")
        shutil.copy2(str(source / "isg-gui"), str(binary))

        # An ELF may pass on the graphical builder but fail on a server.
        # Shorten an existing SONAME in place, preserving the ELF string table.
        binary = directory / "isgctl"
        data = binary.read_bytes()
        dynamic = subprocess.check_output(["readelf", "--wide", "--dynamic", str(binary)],
                                          env=dict(os.environ, LC_ALL="C"))
        target = b"libGL.so.1"
        original = next(name for name in re.findall(rb"\(NEEDED\).*?\[([^\]]+)\]", dynamic)
                        if len(name) >= len(target) and not name.startswith(b"ld-linux"))
        binary.write_bytes(data.replace(original + b"\0", target.ljust(len(original) + 1, b"\0")))
        checksums(directory)
        must_reject(directory, "unexpected DT_NEEDED libraries")
        shutil.copy2(str(source / "isgctl"), str(binary))

        add_v3_note(directory / "isg-sim")
        checksums(directory)
        must_reject(directory, "x86 ISA property exceeds v2")
        shutil.copy2(str(source / "isg-sim"), str(directory / "isg-sim"))

        info = directory / "BUILD-INFO"
        info.write_text(info.read_text().replace("target-cpu=x86-64-v2", "target-cpu=native"))
        checksums(directory)
        must_reject(directory, "unexpected build field rustflags")

        original = (source / "BUILD-INFO").read_text()
        matched = re.search(r"^rust_inputs_sha256=([0-9a-f]{64})$", original, re.MULTILINE)
        digest = matched.group(1)
        changed = ("0" if digest[0] != "0" else "1") + digest[1:]
        info.write_text(original.replace("rust_inputs_sha256=" + digest, "rust_inputs_sha256=" + changed))
        checksums(directory)
        must_reject(directory, "Rust input digest differs from source tree")

        recipe = re.search(r"^release_recipe_sha256=([0-9a-f]{64})$", original, re.MULTILINE).group(1)
        changed = ("0" if recipe[0] != "0" else "1") + recipe[1:]
        info.write_text(original.replace("release_recipe_sha256=" + recipe, "release_recipe_sha256=" + changed))
        checksums(directory)
        must_reject(directory, "release recipe digest differs from source tree")
