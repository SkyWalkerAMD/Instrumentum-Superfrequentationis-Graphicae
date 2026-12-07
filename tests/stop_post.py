"""systemd ExecStopPost barrier. The recovery binary inherits this exact PID."""
import json
import os
from pathlib import Path
import sys
import time


base = Path(sys.argv[1])
receipt = dict(pid=os.getpid(), result=os.getenv("SERVICE_RESULT"),
               exit_code=os.getenv("EXIT_CODE"), exit_status=os.getenv("EXIT_STATUS"))
staged = base / "post-entered.tmp"
staged.write_text(json.dumps(receipt), encoding="utf-8")
staged.rename(base / "post-entered")
deadline = time.monotonic() + 90
while (base / "hold-post").exists():
    if time.monotonic() >= deadline:
        sys.exit("test observer did not release ExecStopPost")
    time.sleep(0.05)
os.execv(sys.argv[2], sys.argv[2:])
