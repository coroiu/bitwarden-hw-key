#!/bin/sh
# Host test for bhk_usb_layout.h. Needs TinyUSB's src/ directory: pass it as
# $1 or set TINYUSB_SRC (the copy esp-idf-sys downloads lives under
# target/*/build/esp-idf-sys-*/out/managed_components/espressif__tinyusb/src).
set -e
here=$(cd "$(dirname "$0")" && pwd)
src=${1:-$TINYUSB_SRC}
if [ -z "$src" ]; then
    src=$(ls -d "$here"/../../../../target/*/*/build/esp-idf-sys-*/out/managed_components/espressif__tinyusb/src 2>/dev/null | head -1)
fi
[ -d "$src" ] || { echo "TinyUSB src not found; pass it or set TINYUSB_SRC" >&2; exit 2; }
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
cc -std=c11 -Wall -Wextra -Werror -Wno-unused-const-variable -Wno-unused-function \
    -I"$here" -I"$here/.." -I"$src" "$here/layout_test.c" -o "$out/layout_test"
"$out/layout_test"
