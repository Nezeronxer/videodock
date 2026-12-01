#!/bin/sh
set -eu
if [ "$#" -ne 3 ]; then
    echo "Usage: package-linux.sh <desktop> <recovery> <new-archive>" >&2
    exit 2
fi
desktop=$1
recovery=$2
archive=$3
project=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
for executable in "$desktop" "$recovery"; do
    if [ ! -f "$executable" ] || [ ! -x "$executable" ]; then
        echo "Missing executable: $executable" >&2
        exit 1
    fi
done
if [ -e "$archive" ] || [ -L "$archive" ]; then
    echo "Archive already exists: $archive" >&2
    exit 1
fi
temporary=$(mktemp -d)
trap 'rm -rf -- "$temporary"' EXIT
trap 'exit 1' HUP INT TERM
package="$temporary/VideoDock-linux-arch-x86_64"
mkdir -p "$package/bin" "$package/licenses" "$package/assets"
install -m755 "$desktop" "$package/bin/videodock"
install -m755 "$recovery" "$package/bin/videodock-recover"
install -m755 "$project/scripts/rust/install.sh" "$package/install.sh"
install -m644 "$project/assets/videodock.svg" "$package/assets/videodock.svg"
cp -R "$project/LICENSES/." "$package/licenses/"
cp "$project/THIRD-PARTY-NOTICES.md" "$package/"
cp "$project/crates/desktop/attestation/bgutils/LICENSE" "$package/licenses/BgUtils-MIT.txt"
cp "$project/crates/core/src/sabr/LICENSE.googlevideo" "$package/licenses/googlevideo-MIT.txt"
cp "$project/crates/core/src/sabr/LICENSE.sabr-rs" "$package/licenses/sabr-rs-MIT.txt"
ffmpeg -L > "$package/licenses/ffmpeg-license.txt" 2>&1
ffmpeg -buildconf > "$package/licenses/ffmpeg-buildconf.txt" 2>&1
printf '%s\n' \
    'Arch Linux x86_64 build. Install matching runtime packages: qt6-base qt6-declarative qt6-webengine qt6-5compat qt6-svg ffmpeg xdg-utils. Run bin/videodock, or install for the current user with ./install.sh --prebuilt. Other distributions require a matching build or Flatpak; this is not a portable glibc bundle.' \
    'The per-user installer provides a stable launch command and independent recovery helper for updates on Arch. A standalone executable or a system package must be updated manually. Keep this archive outside the installed application directory.' \
    'Manual recovery: bin/videodock-recover --restore-install <absolute-stage-or-backup-path> <absolute-installation-directory> <absolute-profile-path>. It refuses changed profiles or conflicting installations; keep all files if recovery fails.' \
    'If the installed candidate is damaged after exchange: bin/videodock-recover --export-install-previous <absolute-stage-or-backup-path> <absolute-installation-directory> <absolute-profile-path> <new-absolute-export-path>. The exported profile is the old snapshot, not the current profile; newer data remains in the original profile.' \
    > "$package/README.txt"
tar -czf "$archive" -C "$temporary" VideoDock-linux-arch-x86_64
