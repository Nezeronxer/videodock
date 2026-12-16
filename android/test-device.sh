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
javac --release 8 -cp "$J" -d "$work/classes" android/test/CatalogTest.java android/src/app/videodock/{Google,Links}.java
"$A/d8" --min-api 29 --lib "$J" --classpath "$work/classes" --output "$work" "$work"/classes/app/videodock/tests/*.class
"$A/aapt2" link -I "$J" -A "$work/assets" -o "$work/test.apk" --manifest android/test/AndroidManifest.xml
jar uf "$work/test.apk" -C "$work" classes.dex
bash android/sign.sh "$work/test.apk" "$work/signed.apk"
filter=${1:-.*}
[[ "$filter" =~ ^[a-zA-Z0-9.*\|]+$ ]] || { echo "Invalid filter" >&2; exit 2; }
awk -v pattern="^($filter)$" '$1 ~ pattern {print $1}' android/samples.tsv > "$work/expected"
awk 'seen[$0]++ {bad=1} END {if (NR == 0 || bad) exit 1}' "$work/expected" || {
    echo "No matching samples or duplicate sample names" >&2
    exit 2
}
adb install --no-incremental -t -r "$work/signed.apk"
adb shell "am instrument -w -r -e filter '$filter' app.videodock.tests/.CatalogTest" | tee "$work/results"
awk '
    FILENAME == ARGV[1] {expected[$1]=1; next}
    {sub(/\r$/, "")}
    /^INSTRUMENTATION_STATUS: sample=/ {
        name=substr($2, 8)
        if (!(name in expected) || $3 != "PASS") bad=1
        delete expected[name]
    }
    /^INSTRUMENTATION_CODE:/ {if ($0 != "INSTRUMENTATION_CODE: -1") bad=1; codes++}
    END {if (length(expected) || codes != 1 || bad) exit 1}
' "$work/expected" "$work/results"
