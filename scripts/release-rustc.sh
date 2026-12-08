#!/usr/bin/env bash
set -eu
compiler=$1
shift
# Cargo fingerprints static release flags. Resolve per-build paths at the
# compiler boundary, including the generated GLX and EGL binding sources.
maps=("--remap-path-prefix=$ISG_RELEASE_TMP=/usr/src/isg-tmp"
      "--remap-path-prefix=$ISG_RELEASE_SOURCE=/usr/src/isg"
      "--remap-path-prefix=$ISG_RELEASE_CARGO=/usr/src/isg-registry"
      "--remap-path-prefix=$ISG_RELEASE_TARGET=/usr/src/isg-target")
# cargo vendor can use a directory outside both CARGO_HOME and the checkout.
# Normalize crate source filenames from the registry and from vendor alike.
if [[ -n ${CARGO_MANIFEST_DIR:-} && $CARGO_MANIFEST_DIR != "$ISG_RELEASE_SOURCE" &&
      $CARGO_MANIFEST_DIR != "$ISG_RELEASE_SOURCE/"* && -n ${CARGO_PKG_NAME:-} && -n ${CARGO_PKG_VERSION:-} ]]; then
    maps+=("--remap-path-prefix=$CARGO_MANIFEST_DIR=/usr/src/isg-registry/$CARGO_PKG_NAME-$CARGO_PKG_VERSION")
fi
exec "$compiler" "$@" "${maps[@]}"
