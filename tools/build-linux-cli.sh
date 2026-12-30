#!/bin/sh
# The Linux command line people install with one command: `sh tools/build-linux-cli.sh` on Linux.
# It may need nothing but the C library, because a server has no GTK, WebKit or D-Bus. This script refuses anything else.
set -eu
cd "$(dirname "$0")/../frontend/src-tauri"
# The program must not name the home folder of the person who built it.
hide="--remap-path-prefix=$HOME=/build"
if [ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]; then
  CARGO_ENCODED_RUSTFLAGS="$CARGO_ENCODED_RUSTFLAGS$(printf '\037')$hide"
else
  # Apart from the rest: the home folder's name may hold a space.
  CARGO_ENCODED_RUSTFLAGS="$(printf '%s' "${RUSTFLAGS:+$RUSTFLAGS }" | tr -s ' ' '\037')$hide"
fi
export CARGO_ENCODED_RUSTFLAGS
LIBZ_SYS_STATIC=1 cargo build --release --locked --bin firesend --features portable-cli
BIN="${CARGO_TARGET_DIR:-target}/release/firesend"
extra=$(objdump -p "$BIN" | awk '$1 == "NEEDED" { print $2 }' | grep -vE '^(libc|libm|libgcc_s|libdl|libpthread|librt|ld-linux-x86-64)\.so' || true)
[ -z "$extra" ] || { echo "firesend needs more than the C library: $extra" >&2; exit 1; }
echo "$BIN: oldest C library it runs with: $(objdump -T "$BIN" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -1)"
