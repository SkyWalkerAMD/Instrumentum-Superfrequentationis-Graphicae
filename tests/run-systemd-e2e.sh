#!/usr/bin/env bash
set -eu
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
# dbus-python and PyGObject are installed for the distribution interpreter.
exec /usr/bin/python3 -B "$here/systemd_e2e.py" "$@"
