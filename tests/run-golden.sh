#!/usr/bin/env bash
set -eu
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
exec python3 -B "$here/golden.py" "${1:-$here/..}"
