#!/usr/bin/env bash
# Install (or update) Atmosify for this user: atmosify-gui, atmosify-player, atmosify-store and
# the atmosify CLI
# (the GUI points at it for the one-time `atmosify atmos setup`).
#
#   tools/install.sh               build this source tree (release) and install it
#   tools/install.sh --no-build    install what target/release already holds
#   tools/install.sh --uninstall   remove everything this script installed
#
# Idempotent, and only ever one version: each run builds the current source and replaces the whole
# install with it (a fresh folder swapped in for the old one, so no stale binaries or libraries
# survive). Per user, no sudo; PREFIX (default ~/.local) moves it:
#   $PREFIX/lib/atmosify/                    the binaries, ONNX Runtime's provider libraries, VERSION
#   $PREFIX/bin/atmosify{,-gui,-player}      launchers
#   $PREFIX/share/applications/atmosify{,-player,-store}.desktop
#   $PREFIX/share/icons/hicolor/scalable/apps/atmosify{,-player}.svg
# Settings, models, caches and renders are never touched (~/.config/atmosify, ~/.local/share/atmosify,
# ~/.cache/atmosify, ~/Music/atmosify).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"
LIB="$PREFIX/lib/atmosify"
BIN="$PREFIX/bin"
APPS="$PREFIX/share/applications"
ICONS="$PREFIX/share/icons/hicolor/scalable/apps"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}/release"
BINS=(atmosify-gui atmosify-player atmosify-store atmosify)
MARK="# Installed by Atmosify's tools/install.sh"

say() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

refresh_menus() {
    command -v update-desktop-database >/dev/null && update-desktop-database -q "$APPS" 2>/dev/null || true
    command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t -f "$PREFIX/share/icons/hicolor" 2>/dev/null || true
}

uninstall() {
    say "Removing Atmosify from $PREFIX"
    rm -rf "$LIB" "$PREFIX/lib/.atmosify."*
    for b in "${BINS[@]}"; do
        if [[ -e "$BIN/$b" ]] && grep -qF "$MARK" "$BIN/$b" 2>/dev/null; then rm -f "$BIN/$b"; fi
    done
    rm -f "$APPS/atmosify.desktop" "$APPS/atmosify-player.desktop" "$APPS/atmosify-store.desktop" "$ICONS/atmosify.svg" "$ICONS/atmosify-player.svg"
    refresh_menus
    say "Done (settings, models, caches and renders are kept)"
}

build=1
case "${1:-}" in
    "") ;;
    --no-build) build=0 ;;
    --uninstall) uninstall; exit 0 ;;
    -h|--help) awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
esac

[[ -f "$ROOT/Cargo.toml" && -d "$ROOT/crates/gui" ]] || die "$ROOT doesn't look like the Atmosify source tree"

if (( build )); then
    command -v cargo >/dev/null || die "cargo not found: install Rust (https://rustup.rs)"
    say "Building release binaries (cargo build --release)"
    (cd "$ROOT" && cargo build --release -p atmosify-gui -p atmosify-cli -p atmosify-store)
fi
for b in "${BINS[@]}"; do
    [[ -x "$TARGET/$b" ]] || die "$TARGET/$b is missing: build first (run without --no-build)"
done

version="$(cd "$ROOT" && sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
commit="$(git -C "$ROOT" describe --always --dirty 2>/dev/null || echo unknown)"
built="$(date -r "$TARGET/atmosify-gui" '+%Y-%m-%d %H:%M')"
stamp="Atmosify $version · $commit · built $built"
previous="$(cat "$LIB/VERSION" 2>/dev/null || true)"

# Stage the new install next to the old one (same filesystem), then swap it in.
mkdir -p "$PREFIX/lib" "$BIN" "$APPS" "$ICONS"
rm -rf "$PREFIX/lib/.atmosify."*            # leftovers of an interrupted run
stage="$(mktemp -d "$PREFIX/lib/.atmosify.new.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
for b in "${BINS[@]}"; do
    install -m 755 "$TARGET/$b" "$stage/$b"
done
# ONNX Runtime's execution-provider libraries (CUDA separation) load from next to the binaries.
# In target/ they are symlinks into ort's download cache: copy the files themselves.
shopt -s nullglob
providers=("$TARGET"/libonnxruntime_providers_*.so)
shopt -u nullglob
if (( ${#providers[@]} )); then
    for p in "${providers[@]}"; do install -m 755 "$(readlink -f "$p")" "$stage/$(basename "$p")"; done
else
    warn "no ONNX Runtime provider libraries in $TARGET: stem separation will run on the CPU only"
fi
echo "$stamp" > "$stage/VERSION"
chmod 755 "$stage"

if [[ -d "$LIB" ]]; then
    old="$PREFIX/lib/.atmosify.old.$$"
    mv "$LIB" "$old"
    mv "$stage" "$LIB"
    rm -rf "$old"
else
    mv "$stage" "$LIB"
fi
trap - EXIT

# Launchers. Scripts rather than symlinks, so the binaries run from $LIB itself: ONNX Runtime
# finds its provider libraries there, and the GUI finds atmosify-player next to itself.
for b in "${BINS[@]}"; do
    dest="$BIN/$b"
    if [[ -e "$dest" || -L "$dest" ]] && ! grep -qF "$MARK" "$dest" 2>/dev/null; then
        warn "replacing $dest (not installed by this script)"
    fi
    tmp="$(mktemp "$BIN/.$b.XXXXXX")"
    printf '#!/bin/sh\n%s\nexec "%s" "$@"\n' "$MARK" "$LIB/$b" > "$tmp"
    chmod 755 "$tmp"
    mv -f "$tmp" "$dest"
done

# Menu entries and icons (app ids match the windows': atmosify, atmosify-player).
install -m 644 "$ROOT/packaging/linux/atmosify.svg" "$ICONS/atmosify.svg"
install -m 644 "$ROOT/packaging/linux/atmosify-player.svg" "$ICONS/atmosify-player.svg"
cat > "$APPS/atmosify.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Atmosify
GenericName=Immersive upmixer
Comment=Turn stereo songs into Dolby Atmos and multichannel renders
Exec="$BIN/atmosify-gui" %f
Icon=atmosify
Terminal=false
Categories=AudioVideo;Audio;
MimeType=audio/flac;audio/x-flac;audio/wav;audio/x-wav;audio/mpeg;audio/mp4;audio/x-m4a;audio/ogg;audio/opus;audio/x-aiff;audio/x-wavpack;audio/x-ape;
StartupWMClass=atmosify
Keywords=Atmos;surround;upmix;immersive;
EOF
cat > "$APPS/atmosify-player.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Atmosify Player
GenericName=Atmos player
Comment=Play Atmosify renders on the AVR: Dolby Atmos bitstream or multichannel PCM over HDMI
Exec="$BIN/atmosify-player"
Icon=atmosify-player
Terminal=false
Categories=AudioVideo;Audio;Player;
StartupWMClass=atmosify-player
Keywords=Atmos;surround;player;AVR;
EOF
cat > "$APPS/atmosify-store.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Atmosify Store
GenericName=Lossless music store
Comment=Find songs across stores, buy the lossless download, and get it atmosified into the Player
Exec="$BIN/atmosify-store"
Icon=atmosify
Terminal=false
Categories=AudioVideo;Audio;
StartupWMClass=atmosify-store
Keywords=Atmos;buy;store;FLAC;Bandcamp;Beatport;
EOF
refresh_menus

# Anything else answering to these names would mean more than one version.
for b in "${BINS[@]}"; do
    while IFS= read -r p; do
        [[ "$p" == "$BIN/$b" ]] && continue
        [[ "$(readlink -f "$p")" == "$(readlink -f "$BIN/$b")" ]] && continue
        warn "another $b at $p: remove it so only this version runs (rm '$p')"
    done < <(type -ap "$b" 2>/dev/null || true)
done
case ":$PATH:" in *":$BIN:"*) ;; *) warn "$BIN is not on your PATH: add it, or start the apps from the menu" ;; esac
if ! command -v ffmpeg >/dev/null || ! command -v ffprobe >/dev/null; then
    warn "ffmpeg/ffprobe not found: Atmosify needs them (Fedora: dnf install ffmpeg-free)"
fi

if [[ -n "$previous" && "$previous" != "$stamp" ]]; then say "Replaced: $previous"; fi
say "Installed: $stamp"
say "  $LIB  ·  launchers in $BIN  ·  menu: Atmosify, Atmosify Player"
running="$(pgrep -x 'atmosify-gui|atmosify-player' -d ' ' 2>/dev/null || true)"
[[ -n "$running" ]] && warn "Atmosify is running (pid $running): restart it to use the new version"
exit 0
