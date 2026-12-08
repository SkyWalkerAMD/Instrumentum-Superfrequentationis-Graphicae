"""Pack the public paths supplied by git ls-files -z with reproducible metadata."""

import gzip
import io
import os
from pathlib import Path, PurePosixPath
import sys
import tarfile
import tempfile

PRIVATE_DIRS = {".tmp-codex", ".tmp-isg-qa", ".git", "target", "__pycache__", "rea-db", "unpacked"}
EXCLUDED_EXTENSIONS = {".7z", ".zip", ".exe", ".dll", ".sys", ".qcow2", ".vhdx", ".img", ".pyc"}


def main():
    if len(sys.argv) != 2:
        raise SystemExit("Usage: git ls-files -z | python3 scripts/source-archive.py OUTPUT.tar.gz")
    root = Path(__file__).resolve().parents[1]
    output = Path(sys.argv[1]).resolve()
    if output == root or root in output.parents:
        raise ValueError("Write the source archive outside the checkout")
    records = sys.stdin.buffer.read().split(b"\0")
    if records.pop() != b"" or not records or len(set(records)) != len(records):
        raise ValueError("Expected a nonempty, unique, NUL-terminated file list")
    with tempfile.TemporaryDirectory(dir=str(output.parent), prefix=".isg-archive-") as tmp:
        staged = Path(tmp) / "source.tar.gz"
        with staged.open("wb") as raw, gzip.GzipFile(
            filename="", mode="wb", compresslevel=9, fileobj=raw, mtime=0
        ) as compressed, tarfile.open(fileobj=compressed, mode="w|", format=tarfile.GNU_FORMAT) as tar:
            for record in sorted(records):
                name = record.decode("utf-8")
                relative = PurePosixPath(name)
                if (relative.is_absolute() or relative.as_posix() != name or "\\" in name
                        or ":" in name or ".." in relative.parts):
                    raise ValueError(f"Invalid archive path: {name}")
                if (PRIVATE_DIRS.intersection(part.casefold() for part in relative.parts)
                        or relative.suffix.casefold() in EXCLUDED_EXTENSIONS):
                    raise ValueError(f"Private input or temporary file in source manifest: {name}")
                source = root.joinpath(*relative.parts)
                if source.resolve() != source or not source.is_file():
                    raise ValueError(f"Expected a regular source file: {name}")
                data = source.read_bytes()
                header = tarfile.TarInfo(name)
                hook = name in {"packaging/deb/postinst", "packaging/deb/prerm", "packaging/deb/postrm"}
                shebang = data.startswith(b"#!") and data[2:256].lstrip(b" \t").startswith(b"/")
                header.mode = 0o755 if name.endswith(".sh") or hook or shebang else 0o644
                header.size = len(data)
                tar.addfile(header, io.BytesIO(data))
        os.replace(str(staged), str(output))


if __name__ == "__main__":
    main()
