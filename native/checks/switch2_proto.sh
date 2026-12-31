#!/bin/sh
# Synthetic Switch 2 controller records. No CoreBluetooth or HID connection.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-switch2-proto.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Use CC matching the Rust nightly sanitizer runtime.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        ;;
    *) echo "Use address with FEO_SANITIZER" >&2; exit 2 ;;
esac
"${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror $san -Iengine/dm/host \
    -c native/checks/switch2_proto.c -o "$work/reference.o"
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" \
    native/checks/switch2_proto.rs -Clink-arg="$work/reference.o" -o "$work/check"
unset DM_STICK_DEADZONE_L DM_STICK_DEADZONE_R
"$work/check"
DM_STICK_DEADZONE_L=0 DM_STICK_DEADZONE_R=50 "$work/check"
DM_STICK_DEADZONE_L=51 DM_STICK_DEADZONE_R=017 "$work/check"
