#!/bin/sh
# FireSend GUI build helper for Linux (mirrors build-gui.bat): checks the system libraries, builds the
# .deb, .rpm and AppImage (frontend/src-tauri/tauri.linux.conf.json) and opens the bundle folder.
# Usage: sh build-gui.sh [path to the FireSend repository]   (default: the folder this script is in)
set -eu

REPO=${1:-$(cd "$(dirname "$0")" && pwd)}
if [ ! -d "$REPO/frontend/src-tauri" ]; then
    echo "[ERROR] No 'frontend/src-tauri' found in: $REPO" >&2
    echo "        Run this script from the FireSend folder or pass the folder as the first argument." >&2
    exit 1
fi

echo "============================================================"
echo "  FireSend GUI - Build"
echo "  Repo: $REPO"
echo "============================================================"

for tool in node npm cargo; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "[ERROR] $tool was not found on PATH. Install Node.js 20+ (https://nodejs.org) and Rust (https://rustup.rs), then retry." >&2
        exit 1
    fi
done
echo "[1/3] Node.js $(node --version), $(cargo --version) detected."

missing=""
if command -v pkg-config >/dev/null 2>&1; then
    for lib in webkit2gtk-4.1 javascriptcoregtk-4.1 libsoup-3.0 gtk+-3.0 openssl dbus-1; do
        pkg-config --exists "$lib" || missing="$missing $lib"
    done
else
    missing=" pkg-config"
fi
if [ -n "$missing" ]; then
    echo "[ERROR] Missing development packages (pkg-config):$missing" >&2
    distro=$( (. /etc/os-release && echo "${ID:-} ${ID_LIKE:-}") 2>/dev/null || true)
    case " $distro " in
        *" debian "*|*" ubuntu "*)
            echo "  sudo apt install build-essential pkg-config file libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libssl-dev libdbus-1-dev" >&2 ;;
        *" fedora "*|*" rhel "*)
            echo "  sudo dnf install gcc gcc-c++ make pkgconf-pkg-config file webkit2gtk4.1-devel gtk3-devel libappindicator-gtk3-devel librsvg2-devel openssl-devel dbus-devel" >&2 ;;
        *" arch "*)
            echo "  sudo pacman -S --needed base-devel webkit2gtk-4.1 gtk3 libappindicator-gtk3 librsvg openssl dbus" >&2 ;;
        *" suse "*|*" opensuse "*)
            echo "  sudo zypper install -t pattern devel_basis && sudo zypper install webkit2gtk3-devel gtk3-devel libappindicator3-devel librsvg-devel libopenssl-devel dbus-1-devel" >&2 ;;
        *)
            echo "  Install the development packages for: WebKitGTK 4.1, GTK 3, libsoup 3, OpenSSL, D-Bus, then retry." >&2 ;;
    esac
    exit 1
fi

echo "[2/3] Building the Tauri GUI and the Linux packages (a few minutes)..."
cd "$REPO/frontend"
[ -d node_modules ] || npm ci
npm run desktop:build

BUNDLE="${CARGO_TARGET_DIR:-$REPO/frontend/src-tauri/target}/release/bundle"
if [ ! -d "$BUNDLE" ]; then
    echo "[ERROR] Build completed but no bundle folder was found at: $BUNDLE" >&2
    exit 1
fi
echo "[3/3] Build successful:"
ls -1 "$BUNDLE"/deb/*.deb "$BUNDLE"/rpm/*.rpm "$BUNDLE"/appimage/*.AppImage 2>/dev/null || true
if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && command -v xdg-open >/dev/null 2>&1; then
    xdg-open "$BUNDLE" >/dev/null 2>&1 &
fi
