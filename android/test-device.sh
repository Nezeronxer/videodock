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
adb shell "am instrument -w -r -e filter '$filter' app.videodock.tests/.CatalogTest"
