#!/bin/sh
set -eu
prebuilt=0
case "$#" in
    0) project=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd) ;;
    1) if [ "$1" != --prebuilt ] || [ "$(uname -s)" != Linux ]; then
           echo 'Usage: install.sh [--prebuilt (Linux package only)]' >&2
           exit 2
       fi
       prebuilt=1
       project=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd) ;;
    *) echo 'Usage: install.sh [--prebuilt (Linux package only)]' >&2; exit 2 ;;
esac
stage_notices() {
    licenses=$1
    mkdir -p "$licenses"
    if [ "$prebuilt" -eq 1 ]; then
        cp -R "$project/licenses/." "$licenses/"
        cp "$project/THIRD-PARTY-NOTICES.md" "$(dirname "$licenses")/THIRD-PARTY-NOTICES.md"
        return
    fi
    cp -R "$project/LICENSES/." "$licenses/"
    cp "$project/THIRD-PARTY-NOTICES.md" "$(dirname "$licenses")/THIRD-PARTY-NOTICES.md"
    cp "$project/crates/desktop/attestation/bgutils/LICENSE" "$licenses/BgUtils-MIT.txt"
    cp "$project/crates/core/src/sabr/LICENSE.googlevideo" "$licenses/googlevideo-MIT.txt"
    cp "$project/crates/core/src/sabr/LICENSE.sabr-rs" "$licenses/sabr-rs-MIT.txt"
    ffmpeg -L > "$licenses/ffmpeg-license.txt" 2>&1
    ffmpeg -buildconf > "$licenses/ffmpeg-buildconf.txt" 2>&1
    if command -v qmake6 >/dev/null; then
        qmake6 -query QT_VERSION > "$licenses/qt-version.txt"
    elif command -v qmake >/dev/null; then
        qmake -query QT_VERSION > "$licenses/qt-version.txt"
    fi
}
install_stage=
install_published=0
install_exchange=0
install_exchanged=0
install_exchange_started=0
cleanup_install() {
    install_result=$?
    if [ -n "$install_stage" ]; then
        if [ "$install_result" -eq 0 ] && [ "$install_exchange" -eq 1 ] && [ "$install_exchanged" -eq 1 ]; then
            install_backup="$(dirname "$install_stage")/.videodock-backup.${install_stage##*.videodock-install.}"
            if [ -e "$install_backup" ] || [ -L "$install_backup" ]; then
                echo "Backup destination already exists; retaining $install_stage" >&2
                return 1
            fi
            mv -T --no-clobber "$install_stage" "$install_backup" || return 1
            if [ -e "$install_stage" ] || [ -L "$install_stage" ]; then
                echo "Could not preserve installation backup: $install_stage" >&2
                return 1
            fi
            sync -f "$(dirname "$install_backup")" || return 1
            return 0
        fi
        if [ "$install_result" -ne 0 ]; then
            if [ "$install_exchange_started" -eq 1 ] && [ "$install_exchanged" -eq 0 ]; then
                echo "Exchange outcome is uncertain; retaining $install_stage" >&2
                return "$install_result"
            fi
            if [ "$install_exchanged" -eq 1 ]; then
                mv --exchange -T "$install_candidate" "$install_destination" || return 1
                sync -f "$(dirname "$install_stage")" || return 1
                echo "Retaining installation transaction for recovery: $install_stage" >&2
                return "$install_result"
            elif [ "$install_published" -eq 1 ] && { [ -e "$install_destination" ] || [ -L "$install_destination" ]; }; then
                mv "$install_destination" "$install_stage/failed" || return 1
            fi
            if [ -e "$install_stage/previous" ] || [ -L "$install_stage/previous" ]; then
                mv "$install_stage/previous" "$install_destination" || return 1
            fi
        fi
        rm -rf -- "$install_stage"
    fi
    return "$install_result"
}
trap cleanup_install EXIT
trap 'exit 1' HUP INT TERM
ensure_no_recovery() {
    for recovery in "$1"/.videodock-update-* "$1"/.videodock-preparing-*; do
        if [ -e "$recovery" ] || [ -L "$recovery" ]; then
            printf 'Retained update recovery data; refusing to discard: %s\n' "$recovery" >&2
            return 1
        fi
    done
}
stage_install() {
    install_destination=$1
    ensure_no_recovery "$install_destination"
    if [ "$install_exchange" -eq 1 ]; then
        for pending in "$(dirname "$install_destination")"/.videodock-install.*; do
            if [ -e "$pending" ] || [ -L "$pending" ]; then
                printf 'Unresolved previous installation; refusing to replace: %s\n' "$pending" >&2
                return 1
            fi
        done
    fi
    mkdir -p "$(dirname "$install_destination")"
    if [ "$install_exchange" -eq 1 ]; then
        install_stage=$(mktemp -d "$(dirname "$install_destination")/.videodock-preparing-install.XXXXXX")
    else
        install_stage=$(mktemp -d "$(dirname "$install_destination")/.videodock-install.XXXXXX")
    fi
    install_candidate="$install_stage/$(basename "$install_destination")"
}
publish_install() {
    if [ -e "$install_destination" ] || [ -L "$install_destination" ]; then
        if [ "$install_exchange" -eq 1 ]; then
            "$recovery_binary" --prepare-install "$install_stage" "$install_destination" "$install_profile"
            sync -f "$install_stage"
            prepared_stage=$install_stage
            published_stage="$(dirname "$install_stage")/.videodock-install.${install_stage##*.videodock-preparing-install.}"
            install_exchange_started=1
            mv -T --no-clobber "$prepared_stage" "$published_stage"
            if [ -e "$prepared_stage" ] || [ -L "$prepared_stage" ]; then
                echo "Transaction destination already exists; retaining $prepared_stage" >&2
                return 1
            fi
            install_stage=$published_stage
            install_candidate="$install_stage/$(basename "$install_destination")"
            sync -f "$(dirname "$install_stage")"
            mv --exchange -T "$install_candidate" "$install_destination"
            install_exchanged=1
            sync -f "$install_destination"
            ensure_no_recovery "$install_candidate"
            return
        fi
        mv "$install_destination" "$install_stage/previous"
        ensure_no_recovery "$install_stage/previous"
    fi
    install_published=1
    mv "$install_candidate" "$install_destination"
}
case "$(uname -s)" in
  Linux)
    install_exchange=1
    mkdir -p "$HOME/.local/lib"
    exec 9< "$HOME/.local/lib"
    if ! flock -n 9; then
        echo 'Another installation is running; refusing to replace VideoDock' >&2
        exit 1
    fi
    old_binary="$HOME/.local/lib/videodock/videodock"
    if [ -e "$old_binary" ] || [ -L "$old_binary" ]; then
        if [ -L "$old_binary" ] || [ ! -f "$old_binary" ]; then
            echo 'Existing VideoDock executable is unsafe; refusing to replace it' >&2
            exit 1
        fi
        if ! ( : <> "$old_binary" ) 2>/dev/null; then
            echo 'Existing VideoDock is running or cannot be locked; refusing to replace it' >&2
            exit 1
        fi
        exec 8<> "$old_binary"
    fi
    if [ "$prebuilt" -eq 1 ]; then
        binary="$project/bin/videodock"
        recovery_binary="$project/bin/videodock-recover"
        for candidate in "$binary" "$recovery_binary" "$project/assets/videodock.svg" "$project/THIRD-PARTY-NOTICES.md"; do
            if [ ! -f "$candidate" ] || [ -L "$candidate" ]; then
                echo "Invalid package file: $candidate" >&2
                exit 1
            fi
        done
        if [ ! -x "$binary" ] || [ ! -x "$recovery_binary" ] || [ ! -d "$project/licenses" ] ||
           [ -L "$project/licenses" ]; then
            echo 'Invalid package contents' >&2
            exit 1
        fi
    else
        build="${CARGO_TARGET_DIR:-$HOME/.cache/videodock-rust-target}"
        binary="$build/release/videodock-desktop"
        recovery_binary="$build/release/videodock-recover"
        "$project/scripts/rust/build.sh"
        CARGO_TARGET_DIR="$build" cargo build --manifest-path "$project/Cargo.toml" --locked --release -p videodock-core --bin videodock-recover
    fi
    stage_install "$HOME/.local/lib/videodock"
    install -Dm755 "$binary" "$install_candidate/videodock"
    install -Dm755 "$recovery_binary" "$install_candidate/videodock-recover"
    recovery_root="$HOME/.local/lib/videodock-recovery"
    if [ -L "$recovery_root" ]; then
        echo 'Unsafe recovery directory' >&2
        exit 1
    fi
    if [ ! -e "$recovery_root" ]; then
        mkdir -m 700 "$recovery_root"
        sync -f "$HOME/.local/lib"
    fi
    if [ ! -d "$recovery_root" ] || [ "$(stat -c %u "$recovery_root")" != "$(id -u)" ] ||
       [ "$(stat -c %a "$recovery_root")" != 700 ]; then
        echo 'Unsafe recovery directory' >&2
        exit 1
    fi
    recovery_hash=$(sha256sum "$install_candidate/videodock-recover" | cut -d ' ' -f 1)
    recovery_version="$recovery_root/$recovery_hash"
    if [ -e "$recovery_version" ] || [ -L "$recovery_version" ]; then
        if [ -L "$recovery_version" ] || [ ! -d "$recovery_version" ] ||
           [ "$(stat -c %u "$recovery_version")" != "$(id -u)" ] ||
           [ "$(stat -c %a "$recovery_version")" != 700 ]; then
            echo 'Conflicting recovery version' >&2
            exit 1
        fi
        if [ ! -e "$recovery_version/videodock-recover" ] &&
           [ ! -L "$recovery_version/videodock-recover" ]; then
            recovery_temporary=$(mktemp "$recovery_version/.preparing-helper.XXXXXX")
            install -m755 "$install_candidate/videodock-recover" "$recovery_temporary"
            if [ "$(sha256sum "$recovery_temporary" | cut -d ' ' -f 1)" != "$recovery_hash" ] ||
               ! cmp -s "$install_candidate/videodock-recover" "$recovery_temporary"; then
                echo 'Recovery tool changed during staging; retaining staged copy' >&2
                exit 1
            fi
            sync -f "$recovery_temporary"
            mv -T --no-clobber "$recovery_temporary" "$recovery_version/videodock-recover"
            if [ -e "$recovery_temporary" ] || [ -L "$recovery_temporary" ]; then
                echo 'Recovery tool appeared concurrently; retaining staged copy' >&2
                exit 1
            fi
            sync -f "$recovery_version"
        fi
        if [ -L "$recovery_version/videodock-recover" ] ||
           [ ! -f "$recovery_version/videodock-recover" ] ||
           [ "$(stat -c %u "$recovery_version/videodock-recover")" != "$(id -u)" ] ||
           [ "$(stat -c %a "$recovery_version/videodock-recover")" != 755 ] ||
           [ "$(stat -c %h "$recovery_version/videodock-recover")" != 1 ] ||
           ! cmp -s "$install_candidate/videodock-recover" "$recovery_version/videodock-recover"; then
            echo 'Conflicting recovery version' >&2
            exit 1
        fi
    else
        recovery_stage=$(mktemp -d "$recovery_root/.preparing.XXXXXX")
        install -m755 "$install_candidate/videodock-recover" "$recovery_stage/videodock-recover"
        if [ "$(sha256sum "$recovery_stage/videodock-recover" | cut -d ' ' -f 1)" != "$recovery_hash" ] ||
           ! cmp -s "$install_candidate/videodock-recover" "$recovery_stage/videodock-recover"; then
            echo 'Recovery tool changed during staging; retaining staged copy' >&2
            exit 1
        fi
        sync -f "$recovery_stage"
        mv -T --no-clobber "$recovery_stage" "$recovery_version"
        if [ -e "$recovery_stage" ]; then
            echo 'Recovery version appeared concurrently; retaining staged copy' >&2
            exit 1
        fi
        sync -f "$recovery_root"
    fi
    printf 'Recovery tool: %s\n' "$recovery_version/videodock-recover"
    if ! launcher_check=$("$recovery_version/videodock-recover" --check-launcher) ||
       [ "$launcher_check" != 'videodock-launcher-v1' ]; then
        echo 'Recovery launcher cannot start; refusing to replace entry points' >&2
        exit 1
    fi
    exec 7<> "$install_candidate/videodock"
    stage_notices "$install_candidate/licenses"
    if [ -e "$old_binary" ]; then
        if [ "${VIDEODOCK_DATA_DIR+x}" ]; then
            install_profile=$VIDEODOCK_DATA_DIR
        else
            case "${XDG_DATA_HOME:-}" in
                /*) install_profile="$XDG_DATA_HOME/videodock" ;;
                *) install_profile="$HOME/.local/share/videodock" ;;
            esac
        fi
        case "$install_profile" in
            /*) ;;
            *) echo 'VideoDock profile must be an absolute path; refusing to replace' >&2; exit 1 ;;
        esac
        if [ ! -d "$install_profile" ]; then
            echo 'VideoDock profile is missing; refusing to replace' >&2
            exit 1
        fi
        install_profile=$(CDPATH= cd -- "$install_profile" && pwd -P)
        exec 6<> "$install_profile/state.lock"
        if ! flock -n 6; then
            echo 'VideoDock profile is in use; refusing to replace' >&2
            exit 1
        fi
    fi
    mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications"
    launch_entry="$HOME/.local/bin/videodock"
    if [ -e "$launch_entry" ] || [ -L "$launch_entry" ]; then
        if [ -L "$launch_entry" ]; then
            case "$(readlink "$launch_entry")" in
                "$old_binary"|"$recovery_root"/*/videodock-recover) ;;
                *) echo 'Existing VideoDock command has an unexpected target; refusing to replace it' >&2; exit 1 ;;
            esac
        else
            if [ ! -f "$launch_entry" ] || [ "$(stat -c %u "$launch_entry")" != "$(id -u)" ] ||
               [ "$(stat -c %a "$launch_entry")" != 755 ] || [ "$(stat -c %h "$launch_entry")" != 1 ]; then
                echo 'Existing VideoDock command is unrecognized; refusing to replace it' >&2
                exit 1
            fi
            launch_hash=$(sha256sum "$launch_entry" | cut -d ' ' -f 1)
            launch_version="$recovery_root/$launch_hash"
            launch_reference="$launch_version/videodock-recover"
            if [ -e "$launch_version" ] || [ -L "$launch_version" ]; then
                if [ -L "$launch_version" ] || [ ! -d "$launch_version" ] ||
                   [ "$(stat -c %u "$launch_version")" != "$(id -u)" ] ||
                   [ "$(stat -c %a "$launch_version")" != 700 ]; then
                    echo 'Existing VideoDock recovery directory is unsafe; refusing to replace entry' >&2
                    exit 1
                fi
            fi
            if [ ! -e "$launch_reference" ] && [ ! -L "$launch_reference" ]; then
                launch_install="$HOME/.local/lib/videodock"
                if [ -L "$launch_install" ] || [ ! -d "$launch_install" ] ||
                   [ "$(stat -c %u "$launch_install")" != "$(id -u)" ]; then
                    echo 'Existing VideoDock installation is unsafe; refusing to replace entry' >&2
                    exit 1
                fi
                launch_install_mode=$(stat -c %a "$launch_install")
                if [ $((0$launch_install_mode & 022)) -ne 0 ]; then
                    echo 'Existing VideoDock installation is unsafe; refusing to replace entry' >&2
                    exit 1
                fi
                launch_reference="$launch_install/videodock-recover"
            fi
            if [ -L "$launch_reference" ] || [ ! -f "$launch_reference" ] ||
               [ "$(stat -c %u "$launch_reference")" != "$(id -u)" ] ||
               [ "$(stat -c %a "$launch_reference")" != 755 ] ||
               [ "$(stat -c %h "$launch_reference")" != 1 ] ||
               ! cmp -s "$launch_entry" "$launch_reference"; then
                echo 'Existing VideoDock command is unrecognized; refusing to replace it' >&2
                exit 1
            fi
        fi
    fi
    executable=$(printf '%s' "$launch_entry" | sed 's/\\/\\\\/g;s/"/\\"/g;s/%/%%/g')
    legacy_executable=$(printf '%s' "$old_binary" | sed 's/\\/\\\\/g;s/"/\\"/g;s/%/%%/g')
    desktop_entry="$HOME/.local/share/applications/videodock.desktop"
    if [ -L "$desktop_entry" ] || { [ -e "$desktop_entry" ] && [ ! -f "$desktop_entry" ]; }; then
        echo 'Existing VideoDock desktop entry is unsafe; refusing to replace it' >&2
        exit 1
    fi
    desktop_stage=$(mktemp "$HOME/.local/share/applications/.videodock-desktop.XXXXXX")
    if [ -f "$desktop_entry" ]; then
        desktop_section=
        desktop_count=0
        desktop_invalid=0
        while IFS= read -r desktop_line || [ -n "$desktop_line" ]; do
            case "$desktop_line" in
                \[*\]) desktop_section=$desktop_line ;;
            esac
            if [ "$desktop_section" = '[Desktop Entry]' ]; then
                case "$desktop_line" in
                    Exec=*)
                        desktop_count=$((desktop_count + 1))
                        case "$desktop_line" in
                            "Exec=\"$legacy_executable\""|"Exec=\"$executable\"")
                                desktop_line="Exec=\"$executable\"" ;;
                            *) desktop_invalid=1 ;;
                        esac
                        ;;
                esac
            fi
            printf '%s\n' "$desktop_line"
        done < "$desktop_entry" > "$desktop_stage"
        if [ "$desktop_count" -ne 1 ] || [ "$desktop_invalid" -ne 0 ]; then
            rm -- "$desktop_stage"
            echo 'Existing VideoDock desktop entry has an unexpected command; refusing to replace it' >&2
            exit 1
        fi
        chmod --reference="$desktop_entry" "$desktop_stage"
    else
        cat > "$desktop_stage" <<EOF
[Desktop Entry]
Type=Application
Name=VideoDock
Comment=Video downloader written in Rust
Exec="$executable"
Icon=videodock
Terminal=false
Categories=AudioVideo;Network;
EOF
        chmod 644 "$desktop_stage"
    fi
    launch_stage=$(mktemp -d "$HOME/.local/bin/.videodock-entry.XXXXXX")
    install -m755 "$recovery_version/videodock-recover" "$launch_stage/videodock"
    if [ "$(sha256sum "$launch_stage/videodock" | cut -d ' ' -f 1)" != "$recovery_hash" ]; then
        echo 'Recovery launcher changed during staging; refusing to replace entry point' >&2
        exit 1
    fi
    sync -f "$launch_stage/videodock"
    mv -Tf -- "$launch_stage/videodock" "$launch_entry"
    rmdir "$launch_stage"
    sync -f "$HOME/.local/bin"
    mv -Tf -- "$desktop_stage" "$desktop_entry"
    sync -f "$HOME/.local/share/applications"
    publish_install
    install -Dm644 "$project/assets/videodock.svg" "$HOME/.local/share/icons/hicolor/scalable/apps/videodock.svg"
    ;;
  Darwin)
    export PATH="/opt/homebrew/opt/qtbase/bin:/opt/homebrew/opt/qttools/bin:/usr/local/opt/qtbase/bin:/usr/local/opt/qttools/bin:$PATH"
    build="${CARGO_TARGET_DIR:-$HOME/Library/Caches/VideoDock/build}"
    binary="$build/release/videodock-desktop"
    app="${VIDEODOCK_MAC_APP:-$HOME/Applications/VideoDock.app}"
    case "$app" in /*.app) ;; *) echo 'Expected an absolute .app destination' >&2; exit 1 ;; esac
    "$project/scripts/rust/build.sh"
    stage_install "$app"
    app=$install_candidate
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp "$binary" "$app/Contents/MacOS/VideoDock"
    stage_notices "$app/Contents/Resources/licenses"
    if [ -n "${VIDEODOCK_INTEL_MEDIA:-}" ]; then
        # The pinned media tools resolve their dependencies relative to Contents/MacOS.
        mkdir -p "$app/Contents/Frameworks"
        cp "$VIDEODOCK_INTEL_MEDIA/Frameworks/"*.dylib "$app/Contents/Frameworks/"
        cp -R "$VIDEODOCK_INTEL_MEDIA/Resources/licenses/Homebrew" "$licenses/"
    elif command -v brew >/dev/null; then
        formulae=""
        for formula in qtbase qtdeclarative qtwebengine qttools qt5compat qtsvg ffmpeg-full; do
            prefix=$(brew --prefix "$formula")
            if [ -d "$prefix" ]; then formulae="$formulae $formula"; fi
        done
        if [ -n "$formulae" ]; then
            dependencies=$(brew deps --union --installed $formulae)
            for formula in $(printf '%s\n' $formulae $dependencies | sort -u); do
                prefix=$(brew --prefix "$formula")
                destination="$licenses/Homebrew/$formula"
                mkdir -p "$destination"
                for notice in "$prefix"/LICENSE* "$prefix"/LICENCE* "$prefix"/COPYING* "$prefix"/NOTICE* "$prefix"/AUTHORS* "$prefix"/.brew; do
                    if [ -e "$notice" ]; then cp -R "$notice" "$destination/"; fi
                done
            done
        fi
    fi
    for tool in ffmpeg ffprobe yt-dlp deno; do
        install -m755 "$(command -v "$tool")" "$app/Contents/MacOS/$tool"
    done
    cp "$project/assets/videodock.icns" "$app/Contents/Resources/VideoDock.icns"
    version=$(sed -n 's/^version = "\([0-9][0-9.]*\)"$/\1/p' "$project/Cargo.toml")
    [ -n "$version" ] || { echo "Workspace release version absent" >&2; exit 1; }
    cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleName</key><string>VideoDock</string><key>CFBundleIdentifier</key><string>com.nezeronxer.videodock</string><key>CFBundleExecutable</key><string>VideoDock</string><key>CFBundleIconFile</key><string>VideoDock.icns</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleShortVersionString</key><string>$version</string><key>CFBundleVersion</key><string>$version</string><key>NSHighResolutionCapable</key><true/></dict></plist>
EOF
    command -v macdeployqt >/dev/null
    identity='VideoDock Self-Signed'
    set -- "$app" -qmldir="$project/crates/desktop/qml" -executable="$app/Contents/MacOS/ffmpeg" -executable="$app/Contents/MacOS/ffprobe" -always-overwrite
    for qtlib in /opt/homebrew/opt/qt[0-9a-z]*/lib /usr/local/opt/qt[0-9a-z]*/lib; do
        if [ -d "$qtlib" ]; then
            set -- "$@" "-libpath=$qtlib"
            # macdeployqt resolves QML @rpath imports from executable rpaths, not -libpath.
            if ! otool -l "$app/Contents/MacOS/VideoDock" | awk -v expected="$qtlib" '$1 == "path" && $2 == expected {found=1} END {exit !found}'; then
                install_name_tool -add_rpath "$qtlib" "$app/Contents/MacOS/VideoDock"
            fi
        fi
    done
    codesign --force --sign "$identity" "$app/Contents/MacOS/yt-dlp" "$app/Contents/MacOS/deno"
    macdeployqt "$@" "-codesign=$identity"
    # The first pass discovers QML plugins after collecting the initial framework graph.
    macdeployqt "$app" -always-overwrite -no-plugins "-codesign=$identity"
    plutil -lint "$app/Contents/Info.plist"
    for tool in VideoDock ffmpeg ffprobe; do
        dependencies=$(otool -L "$app/Contents/MacOS/$tool")
        if printf '%s\n' "$dependencies" | awk 'NR>1 && $1 ~ /^\/(opt\/homebrew|usr\/local|Users)\// {bad=1} END {exit !bad}'; then
            echo "Unbundled library dependency in $tool" >&2
            exit 1
        fi
    done
    for library in "$app/Contents/Frameworks/"*.dylib; do
        [ -f "$library" ] || continue
        # Homebrew dylibs retain ../lib rpaths after Qt flattens them into Frameworks.
        if ! otool -l "$library" | awk '$1 == "path" && $2 == "@loader_path" {found=1} END {exit !found}'; then
            install_name_tool -add_rpath '@loader_path' "$library"
        fi
        codesign --force --sign "$identity" "$library"
    done
    python3 "$project/scripts/rust/repair-macos-frameworks.py" "$app" "$identity"
    codesign --verify --deep --strict "$app"
    "$app/Contents/MacOS/ffmpeg" -version >/dev/null
    "$app/Contents/MacOS/ffprobe" -version >/dev/null
    publish_install
    ;;
  *) echo 'Use build-windows.ps1 on Windows' >&2; exit 1 ;;
esac
printf '%s\n' 'VideoDock installed. FFmpeg/FFprobe must be available in PATH.'
