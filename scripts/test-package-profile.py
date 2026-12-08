"""Write a profile through the installed 0.2 CLI and reopen it across package changes."""

import json
from pathlib import Path
import socket
import struct
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from support import A, Rig, card, equal, stop


class InstalledRig(Rig):
    @property
    def daemon_args(self):
        return [self.bin["isgd"], "--sim", "--socket", self.socket, "--sim-socket", self.sim_socket,
                "--state-dir", self.control_state]

    @property
    def sim_args(self):
        return [self.bin["isg-sim"], "serve", "--socket", self.sim_socket, "--state-dir", self.sim_state]


def bootguard(path):
    request = json.dumps(dict(jsonrpc="2.0", id=1, method="bootguard-status", params={"device": A})).encode()
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(15)
        client.connect(path)
        client.sendall(struct.pack(">I", len(request)) + request)
        with client.makefile("rb") as response:
            length, = struct.unpack(">I", response.read(4))
            if not 1 <= length <= 65536:
                raise ValueError("invalid bootguard reply length")
            reply = json.loads(response.read(length).decode("utf-8"))
    equal([reply["jsonrpc"], reply["id"]], ["2.0", 1], "bootguard RPC envelope")
    return reply["result"]


def check(action, work, control, simulator):
    rig = InstalledRig(Path(work), 570)
    rig.control_state, rig.sim_state = control, simulator
    try:
        rig.start_sim()
        equal(rig.start()["mode"], "sim", "installed simulator confirmed before profile access")
        identity = card(rig.status())["identity"]
        profile = dict(version=2, name="upgrade-test", bdf=A, uuid=identity["uuid"],
                       settings=[dict(kind="power_limit", mw=200000)])
        if action == "seed":
            equal(rig.ctl("profile", "save", "--profile", json.dumps(profile)), profile, "0.2 saved profile")
            rig.ctl("profile", "set-startup", "--device", A, "--name", profile["name"])
        equal(rig.ctl("profile", "show", "--device", A, "--name", profile["name"]), profile,
              "installed CLI reopened the persisted 0.2 profile")
        if action == "verify":
            guard = bootguard(rig.socket)
            equal([guard["device"], guard["startup_profile"], guard["pending_transaction"], guard["inhibited"]],
                  [A, profile["name"], None, True], "unconfirmed 0.2 startup selection survived package changes")
        equal(rig.observe()["writes"], [], "unconfirmed profile produced zero simulated hardware writes")
        print("{}: installed CLI verified {} on {} ({})".format(action, profile["name"], A, profile["uuid"]))
    finally:
        try:
            stop(rig.daemon)
        finally:
            stop(rig.sim)
            rig.log.close()


if __name__ == "__main__":
    if len(sys.argv) != 5 or sys.argv[1] not in ("seed", "verify"):
        sys.exit("usage: test-package-profile.py seed|verify PRIVATE_SOCKET_DIR CONTROL_STATE SIMULATOR_STATE")
    check(*sys.argv[1:])
