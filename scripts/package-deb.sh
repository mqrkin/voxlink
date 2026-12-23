#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY=""
OUT_DIR="$REPO_ROOT/dist"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --binary)
            BINARY="${2:-}"
            shift 2
            ;;
        --out-dir)
            OUT_DIR="${2:-}"
            shift 2
            ;;
        -h|--help)
            echo "Usage: scripts/package-deb.sh --binary <path> [--out-dir <dir>]"
            exit 0
            ;;
        *)
            echo "ERROR: unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

if [[ -z "$BINARY" || ! -x "$BINARY" ]]; then
    echo "ERROR: --binary must point to an executable voxlink binary" >&2
    exit 2
fi

VERSION="$(sed -nE 's/^version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"/\1/p' "$REPO_ROOT/Cargo.toml" | head -n 1)"
ARCH="$(dpkg --print-architecture)"
TMP_DIR="$(mktemp -d /tmp/voxlink-deb-XXXXXX)"
trap 'rm -rf "$TMP_DIR"' EXIT

PKG_ROOT="$TMP_DIR/voxlink_${VERSION}_${ARCH}"
mkdir -p \
    "$PKG_ROOT/DEBIAN" \
    "$PKG_ROOT/usr/bin" \
    "$PKG_ROOT/usr/lib/systemd/user" \
    "$PKG_ROOT/usr/share/applications" \
    "$PKG_ROOT/usr/share/icons/hicolor/scalable/apps" \
    "$PKG_ROOT/usr/share/doc/voxlink"

install -m755 "$BINARY" "$PKG_ROOT/usr/bin/voxlink"
install -m644 "$REPO_ROOT/systemd/voxlink.service" "$PKG_ROOT/usr/lib/systemd/user/voxlink.service"
install -m644 "$REPO_ROOT/assets/voxlink.desktop" "$PKG_ROOT/usr/share/applications/voxlink.desktop"
install -m644 "$REPO_ROOT/assets/voxlink.svg" "$PKG_ROOT/usr/share/icons/hicolor/scalable/apps/voxlink.svg"
install -m644 "$REPO_ROOT/LICENSE" "$PKG_ROOT/usr/share/doc/voxlink/copyright"
install -m644 "$REPO_ROOT/README.md" "$PKG_ROOT/usr/share/doc/voxlink/README.md"

INSTALLED_KB="$(du -sk "$PKG_ROOT/usr" | awk '{print $1}')"

cat > "$PKG_ROOT/DEBIAN/control" <<EOF
Package: voxlink
Version: ${VERSION}
Section: sound
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_KB}
Depends: libc6 (>= 2.39), libstdc++6 (>= 13), libfontconfig1, libxkbcommon0, libwayland-client0, pipewire, wl-clipboard
Recommends: wtype | ydotool, adb, scrcpy, ffmpeg, git
Maintainer: mqrkin <https://github.com/mqrkin/voxlink>
Homepage: https://github.com/mqrkin/voxlink
Description: Zero-app Android Wi-Fi PipeWire mic and git-aware voice dictation
 Turn any Android phone into a wireless Linux PipeWire microphone (zero Android
 app, screen off) plus built-in offline NVIDIA Parakeet TDT 0.6B v3 INT8 and
 cloud Groq/OpenAI/local Whisper voice dictation with Git-aware hotwords.
EOF

mkdir -p "$OUT_DIR"
OUT_DEB="$OUT_DIR/voxlink_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$PKG_ROOT" "$OUT_DEB"
echo "Packaged: $OUT_DEB ($(stat -c%s "$OUT_DEB") bytes)"
