#!/bin/bash
# Test packaged binaries on an authorized ARM64 device, outside the user's library.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $# -gt 1 || ( $# -eq 1 && "$1" != youtube ) ]]; then
    echo "Usage: $0 [youtube]" >&2
    exit 2
fi
apk=dist/VideoDock-Android-arm64.apk
test "$(sha256sum "$apk" | cut -d' ' -f1)" = "$(adb shell 'sha256sum $(pm path app.videodock | cut -d: -f2)' | cut -d' ' -f1)"
# ADB shell does not inherit the VPN route of app.videodock. Verify the saved sample.
if [[ ${1-} == youtube ]]; then
    exec python3 android/check-youtube.py
fi
tmp=$(mktemp -d)
remote=$(adb shell 'mktemp -d /data/local/tmp/videodock.XXXXXXXX')
[[ "$remote" =~ ^/data/local/tmp/videodock\.[a-zA-Z0-9]+$ ]]
trap 'adb shell rm -r "$remote"; rm -r "$tmp"' EXIT
unzip -jq "$apk" 'lib/arm64-v8a/*' -d "$tmp"
adb push "$tmp/." "$remote/"
adb shell "chmod 755 $remote/*.so"
for ext in mp4 mkv mp3 m4a flac wav; do
    type=audio
    if [[ "$ext" == mp4 || "$ext" == mkv ]]; then type=video; fi
    # Keep stdin open until the worker exits, as the Android service does.
    request=$(printf '{"url":"https://www.w3schools.com/html/mov_bbb.mp4","selection":{"container":"%s","media_type":"%s"}}' "$ext" "$type")
    mkfifo "$tmp/$ext"
    exec 3<>"$tmp/$ext"
    echo "$request" >&3
    result=$(timeout 90 adb shell "cd $remote && mkdir $ext && cd $ext && export LD_LIBRARY_PATH=$remote && ../libdock.so" <&3 | tail -1)
    exec 3>&-
    echo "$ext $result"
    grep -Fq "mov_bbb.$ext" <<<"$result"
    adb shell "test -s $remote/$ext/ready/mov_bbb.$ext"
done
