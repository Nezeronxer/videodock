#!/bin/bash
# Keep the production key and its certificate lineage outside the checkout.
set -eu
keydir=${VIDEODOCK_SIGNING_DIR:-$HOME/.local/share/videodock-dev/android-signing}
args=()
if [[ -f "$keydir/lineage" ]]; then
    args+=(--lineage "$keydir/lineage" --rotation-min-sdk-version 28)
fi
"$HOME/.cache/vdroid/android-16/apksigner" sign --v1-signing-enabled false --v2-signing-enabled false --ks "$keydir/release.p12" --ks-key-alias videodock \
    --ks-pass "file:$keydir/pass" "${args[@]}" --out "$2" "$1"
