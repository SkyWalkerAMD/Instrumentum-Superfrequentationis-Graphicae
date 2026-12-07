"""Exercise the released desktop's real rendering and IPC paths on the v2 CPU."""

import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from support import equal, rig


def main():
    if os.geteuid() == 0:
        raise RuntimeError("launch the desktop as the unprivileged monitor account")
    desktop = Path(os.environ["ISG_BINDIR"]) / "isg-gui"
    with rig() as server:
        identity = server.ctl("whoami")
        equal(identity, dict(can_write=False, effective_role="monitor", sim_mode=True), "monitor peer")
        caps = server.ctl("probe-caps")
        devices = {(d["identity"]["bdf"], d["identity"]["uuid"]) for d in caps["devices"]}
        result = subprocess.run([str(desktop), "--socket", server.socket, "--readonly", "--smoke-frames", "24"],
                                stdout=subprocess.PIPE, universal_newlines=True, timeout=420, check=True)
        print(result.stdout, end="", flush=True)
        report = json.loads(result.stdout)
        equal([report["event"], report["frames"], report["connected"], report["identity"], report["backend"]],
              ["isg-gui-smoke", 24, True, identity, "Glow"], "real framebuffer and authenticated GUI connection")
        if ((report["device"], report["uuid"]) not in devices or "llvmpipe" not in report["renderer"].lower()
                or min(report["pixels"]) <= 0 or report["can_write"] is not False):
            raise RuntimeError("unexpected desktop renderer, device or effective role: {!r}".format(report))


if __name__ == "__main__":
    main()
