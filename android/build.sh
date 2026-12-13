#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
source android/env.sh
A=$V/android-16
J=$V/android-36/android.jar
work=$(mktemp -d "$V/package.XXXXXXXX")
trap 'rm -r -- "$work"' EXIT
P=$work/package
L=$P/lib/arm64-v8a
mkdir -p "$L" "$V/res/drawable" "$work/classes" dist
cargo build --locked --release --manifest-path android/Cargo.toml --target aarch64-linux-android -j6
llvm-strip -o "$L/libdock.so" "$CARGO_TARGET_DIR/aarch64-linux-android/release/videodock-android"
llvm-strip --strip-debug -o "$L/libc++_shared.so" "$TOOL/../sysroot/usr/lib/aarch64-linux-android/libc++_shared.so"
for f in ffmpeg ffprobe; do cp "$V/ffmpeg-7.1.2/$f" "$L/lib$f.so"; done
rsvg-convert -w 384 assets/videodock.svg -o "$V/res/drawable/dock.png"
"$A/aapt2" compile --dir "$V/res" -o "$V/resources.zip"
"$A/aapt2" link -o "$V/app.apk" -I "$J" --manifest android/AndroidManifest.xml "$V/resources.zip"
javac --release 8 -encoding UTF-8 -cp "$J" -d "$work/classes" android/src/app/videodock/*.java
java -ea -cp "$work/classes" app.videodock.Links
"$A/d8" --min-api 29 --lib "$J" --output "$P" "$work"/classes/app/videodock/*.class
grep -aq "Lapp/videodock/Updates;" "$P/classes.dex"
mkdir -p "$P/assets"
cp "$V/lame-3.100/COPYING" "$P/assets/LAME-LICENSE.txt"
cp LICENSES/GPL-3.0.txt "$V/ffmpeg-7.1.2/COPYING.LGPLv2.1" THIRD-PARTY-NOTICES.md "$P/assets/"
jar uf "$V/app.apk" -C "$P" classes.dex -C "$P" lib -C "$P" assets
"$A/zipalign" -f -P 16 4 "$V/app.apk" "$V/aligned.apk"
apk=dist/VideoDock-Android-arm64.apk
bash android/sign.sh "$V/aligned.apk" "$apk"
"$A/apksigner" verify --verbose "$apk"
