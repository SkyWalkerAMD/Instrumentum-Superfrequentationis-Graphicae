#!/usr/bin/env bash
# Run on a disposable Linux desktop runner with passwordless sudo, Xvfb and Mesa.
set -euo pipefail
if [[ $# != 1 || $EUID = 0 ]]; then
    echo "Usage (ordinary user): bash tests/run-gui-e2e.sh RELEASE_DIRECTORY" >&2
    exit 2
fi
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
export ISG_BINDIR
ISG_BINDIR=$(realpath -- "$1")
exec python3 -B "$here/gui_e2e.py"
