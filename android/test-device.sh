#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
source android/env.sh
A=$V/android-16
J=$V/android-36/android.jar
work=$(mktemp -d "$V/test.XXXXXXXX")
trap 'rm -r -- "$work"' EXIT
mkdir "$work/classes" "$work/assets"
cp android/samples.tsv "$work/assets/"
javac --release 8 -cp "$J" -d "$work/classes" android/test/CatalogTest.java
"$A/d8" --min-api 29 --lib "$J" --output "$work" "$work"/classes/app/videodock/tests/*.class
"$A/aapt2" link -I "$J" -A "$work/assets" -o "$work/test.apk" --manifest android/test/AndroidManifest.xml
jar uf "$work/test.apk" -C "$work" classes.dex
bash android/sign.sh "$work/test.apk" "$work/signed.apk"
adb install --no-incremental -t -r "$work/signed.apk"
filter=${1:-.*}
[[ "$filter" =~ ^[a-zA-Z0-9.\*\|]+$ ]]
expected=$(awk -v pattern="^($filter)$" '$1 ~ pattern {n++} END {print n+0}' android/samples.tsv)
((expected > 0)) || { echo "No matching samples" >&2; exit 2; }
adb shell "am instrument -w -r -e filter '$filter' app.videodock.tests/.CatalogTest" | tee "$work/results"
grep -q '^INSTRUMENTATION_CODE: -1' "$work/results"
awk -v expected="$expected" '/^INSTRUMENTATION_STATUS: sample=/{n++; if ($3 != "PASS") failed++}
    END {if(n != expected || failed) exit 1}' "$work/results"
