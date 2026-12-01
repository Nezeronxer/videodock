#!/bin/sh
set -eu
# Run under xvfb-run, with binaries from two different builds.
old_binary=$(realpath "${1:?previous binary required}")
new_binary=$(realpath "${2:?candidate binary required}")
scripts=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
old_helper=$(realpath "$(dirname "$old_binary")/videodock-recover")
version=${3:?candidate version required}
mode=${4:-success}
case "$mode" in success|rollback) ;; *) echo "Invalid mode" >&2; exit 1;; esac
case "$version" in *[!0-9.]*|'') echo "Invalid version" >&2; exit 1;; esac
dir=$(mktemp -d /tmp/videodock-linux-update.XXXXXX)
home="$dir/home"
profile="$dir/profile"
install="$home/.local/lib/videodock"
mkdir -p "$home" "$profile/updates" "$dir/package"
chmod 700 "$home" "$profile" "$profile/updates"
export HOME="$home" VIDEODOCK_DATA_DIR="$profile"
export XDG_DATA_HOME="$home/.local/share" XDG_CONFIG_HOME="$home/.config" XDG_CACHE_HOME="$home/.cache"
sh "$scripts/package-linux.sh" "$old_binary" "$old_helper" "$dir/initial.tar.gz"
tar -xzf "$dir/initial.tar.gz" -C "$dir/package"
sh "$dir/package/VideoDock-linux-arch-x86_64/install.sh" --prebuilt
old_hash=$(sha256sum "$install/videodock" | cut -d' ' -f1)
new_hash=$(sha256sum "$new_binary" | cut -d' ' -f1)
[ "$old_hash" != "$new_hash" ] || { echo "Different builds required" >&2; exit 1; }
archive="$profile/updates/VideoDock-$version-linux-arch-x86_64.tar.gz"
if [ -n "${VIDEODOCK_UPDATE_ARCHIVE:-}" ]; then
  cp "$VIDEODOCK_UPDATE_ARCHIVE" "$archive"
  archive_hash=$(tar -xOzf "$archive" VideoDock-linux-arch-x86_64/bin/videodock | sha256sum | cut -d' ' -f1)
  [ "$archive_hash" = "$new_hash" ] || { echo "Archive differs from candidate binary" >&2; exit 1; }
else
  new_helper="$(dirname "$new_binary")/videodock-recover"
  if [ "$mode" = rollback ]; then new_helper="$old_helper"; fi
  sh "$scripts/package-linux.sh" "$new_binary" "$new_helper" "$archive"
fi
digest=$(sha256sum "$archive" | cut -d' ' -f1)
bytes=$(stat -c '%s' "$archive")
state=$(jq -cn --arg sha "$digest" --argjson bytes "$bytes" --arg path "$dir/output" --arg version "$version" \
  '{"_automatic_updates_v1":true,"_update_test":"preserved","onboarding_completed":true,
    "settings":{"autoUpdate":true,"askQuit":false,"path":$path},
    "update":{"status":"ready","version":$version,"url":("https://github.com/Nezeronxer/videodock/releases/download/v"+$version+"/VideoDock-"+$version+"-linux-arch-x86_64.tar.gz"),"sha256":$sha,"bytes":$bytes},
    "jobs":[{"id":"update-history-fixture","kind":"video","title":"Saved history","state":"complete","path":($path+"/saved.mp4")}]}')
sqlite3 "$profile/state.sqlite" "CREATE TABLE state (id INTEGER PRIMARY KEY, value TEXT NOT NULL); INSERT INTO state VALUES (1, '$state');"
export QT_QPA_PLATFORM=xcb LIBGL_ALWAYS_SOFTWARE=1 QTWEBENGINE_CHROMIUM_FLAGS=--disable-gpu
openbox >"$dir/window-manager.log" 2>&1 &
wm=$!
executable="$install/videodock"
before=$(stat -c %i "$executable")
old=
newpid=
cleanup() {
  [ -z "$old" ] || kill "$old" 2>/dev/null || :
  [ -z "$newpid" ] || kill "$newpid" 2>/dev/null || :
  kill "$wm" 2>/dev/null || :
}
trap cleanup EXIT
"$executable" >"$dir/old.log" 2>&1 &
old=$!
i=0
while :; do
  window=$(xdotool search --onlyvisible --all --pid "$old" --name "^VideoDock$" 2>/dev/null | head -1 || :)
  [ -z "$window" ] || break
  kill -0 "$old"
  i=$((i+1)); [ "$i" -lt 150 ]; sleep 0.1
done
sleep 2
xdotool windowactivate --sync "$window" key alt+F4
i=0
while kill -0 "$old" 2>/dev/null; do
  i=$((i+1)); [ "$i" -lt 150 ]; sleep 0.1
done
wait "$old"
old=
i=0
if [ "$mode" = rollback ]; then
  while [ ! -f "$profile/updates/rejected-$digest" ] || [ -z "$(find "$install/.." -maxdepth 1 -name '.videodock-restored.*' -type d -print -quit)" ]; do
    i=$((i+1))
    [ "$i" -lt 400 ] || { cat "$profile"/updates/*.log; exit 1; }
    sleep 0.1
  done
  [ "$old_hash" = "$(sha256sum "$executable" | cut -d' ' -f1)" ]
  "$executable" >"$dir/restored.log" 2>&1 &
  newpid=$!
  i=0
  while :; do
    window=$(xdotool search --onlyvisible --all --pid "$newpid" --name "^VideoDock$" 2>/dev/null | head -1 || :)
    [ -z "$window" ] || break
    kill -0 "$newpid"
    i=$((i+1)); [ "$i" -lt 150 ]; sleep 0.1
  done
else
while :; do
  stage=$(find "$install/.." -maxdepth 1 -type d -name ".videodock-backup.*" -print -quit)
  [ -z "$stage" ] || [ ! -f "$stage/committed" ] || break
  i=$((i+1))
  [ "$i" -lt 400 ] || { cat "$profile"/updates/*.log; exit 1; }
  sleep 0.1
done
newpid=$(cat "$stage/ready")
sleep 3
kill -0 "$newpid"
[ "$before" = "$(stat -c %i "$stage/videodock/videodock")" ]
[ "$before" != "$(stat -c %i "$executable")" ]
[ "$new_hash" = "$(sha256sum "$executable" | cut -d' ' -f1)" ]
fi
sleep 2
kill -0 "$newpid"
sqlite3 "$profile/state.sqlite" 'SELECT value FROM state WHERE id=1;' |
  jq -e '._update_test == "preserved" and .update == null and any(.jobs[]; .id == "update-history-fixture" and .state == "complete")' >"$dir/profile-check.json"
import -window root "$dir/screenshot.png"
printf 'PASS mode=%s version=%s pid=%s evidence=%s\n' "$mode" "$version" "$newpid" "$dir"
