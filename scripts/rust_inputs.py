"""Hash the workspace manifests and complete crates tree independently of its location."""

import hashlib
import os
import stat
import struct
import sys
from pathlib import Path


def checked_stat(path):
    info = path.lstat()
    # FILE_ATTRIBUTE_REPARSE_POINT also catches Windows directory junctions.
    if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
        raise ValueError("linked Rust input: {}".format(path))
    if stat.S_ISREG(info.st_mode) and info.st_nlink > 1:
        raise ValueError("hard-linked Rust input: {}".format(path))
    return info


def file_hash(path):
    before = checked_stat(path)
    if not stat.S_ISREG(before.st_mode):
        raise ValueError("expected a regular Rust input: {}".format(path))
    flags = (os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
             | getattr(os, "O_BINARY", 0))
    digest = hashlib.sha256()
    with os.fdopen(os.open(str(path), flags), "rb") as stream:
        opened = os.fstat(stream.fileno())
        if not os.path.samestat(before, opened) or not stat.S_ISREG(opened.st_mode) or opened.st_nlink > 1:
            raise ValueError("Rust input changed before reading: {}".format(path))
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
        after = os.fstat(stream.fileno())
        if (after.st_size, after.st_mtime_ns) != (opened.st_size, opened.st_mtime_ns):
            raise ValueError("Rust input changed while reading: {}".format(path))
    return digest.digest()


def release_recipe(root):
    """Identify the configuration used to build existing release target artifacts."""
    digest = hashlib.sha256(b"ISG-RELEASE-RECIPE-v1\0")
    for name in (".cargo/config.toml", "scripts/build-release.sh", "scripts/release-rustc.sh"):
        digest.update(name.encode("ascii") + b"\0" + file_hash(Path(root) / name))
    return digest.hexdigest()


def workspace_hashes(root):
    root = Path(root)
    if not stat.S_ISDIR(checked_stat(root).st_mode) or not stat.S_ISDIR(checked_stat(root / "crates").st_mode):
        raise ValueError("expected a workspace and its crates directory")
    files = [root / "Cargo.toml", root / "Cargo.lock"]
    folders = [root / "crates"]
    while folders:
        folder = folders.pop()
        if not stat.S_ISDIR(checked_stat(folder).st_mode):
            raise ValueError("Rust input directory changed: {}".format(folder))
        for entry in folder.iterdir():
            mode = checked_stat(entry).st_mode
            if stat.S_ISDIR(mode):
                folders.append(entry)
            elif stat.S_ISREG(mode):
                files.append(entry)
            else:
                raise ValueError("special file in Rust inputs: {}".format(entry))
    names = sorted((p.relative_to(root).as_posix().encode("utf-8"), p) for p in files)
    digest = hashlib.sha256(b"ISG-RUST-INPUTS-v1\0")
    lock_hash = None
    for name, path in names:
        content = file_hash(path)
        digest.update(struct.pack(">I", len(name)))
        digest.update(name)
        digest.update(content)
        if name == b"Cargo.lock":
            lock_hash = content.hex()
    return digest.hexdigest(), lock_hash


if __name__ == "__main__":
    try:
        if len(sys.argv) == 2:
            print(workspace_hashes(Path(sys.argv[1]))[0])
        elif len(sys.argv) == 3 and sys.argv[1] == "--release-recipe":
            print(release_recipe(Path(sys.argv[2])))
        else:
            sys.exit("Usage: python3 -B scripts/rust_inputs.py [--release-recipe] WORKSPACE")
    except (ValueError, OSError) as exc:
        sys.exit("Rust input digest: {}".format(exc))
