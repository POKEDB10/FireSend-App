#!/bin/sh
# FireSend CLI build helper for Linux (mirrors build-cli.bat): checks the system libraries, builds the
# `firesend` binary and offers to install it to ~/.local/bin.
# Usage: sh build-cli.sh [path to the FireSend repository]   (default: the folder this script is in)
set -eu

REPO=${1:-$(cd "$(dirname "$0")" && pwd)}
if [ ! -d "$REPO/frontend/src-tauri" ]; then
    echo "[ERROR] No 'frontend/src-tauri' found in: $REPO" >&2
    echo "        Run this script from the FireSend folder or pass the folder as the first argument." >&2
    exit 1
fi

echo "============================================================"
echo "  FireSend CLI - Build and Install Helper"
echo "  Repo: $REPO"
echo "============================================================"

if ! command -v cargo >/dev/null 2>&1; then
    echo "[ERROR] cargo was not found on PATH. Install Rust from https://rustup.rs and retry." >&2
    exit 1
fi
echo "[1/3] $(cargo --version) detected."

# The CLI is built from the same crate as the GUI, so it needs the same development libraries.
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

echo "[2/3] Building the native CLI binary (firesend)..."
cd "$REPO/frontend/src-tauri"
# Link the system OpenSSL instead of compiling the vendored copy.
OPENSSL_NO_VENDOR=${OPENSSL_NO_VENDOR:-1} cargo build --release --bin firesend
CLI_SRC="${CARGO_TARGET_DIR:-$REPO/frontend/src-tauri/target}/release/firesend"
if [ ! -x "$CLI_SRC" ]; then
    echo "[ERROR] Build completed but firesend was not found at: $CLI_SRC" >&2
    exit 1
fi
echo "[3/3] CLI build completed: $CLI_SRC"

INSTALL_DST="$HOME/.local/bin/firesend"
echo
echo "Install (user-local, no root needed):"
echo "  install -Dm755 \"$CLI_SRC\" \"$INSTALL_DST\""
if [ -t 0 ]; then
    printf "Run it now? [y/N] "
    read -r answer || answer=""
    case "$answer" in
        y|Y|yes|YES)
            install -Dm755 "$CLI_SRC" "$INSTALL_DST"
            echo "[OK] Installed to $INSTALL_DST"
            case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) echo "Note: $HOME/.local/bin is not on your PATH." ;; esac ;;
    esac
fi
