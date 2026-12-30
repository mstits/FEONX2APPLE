#!/bin/sh
# Pure record tests only. Never link the CoreAudio or HID implementation.
set -eu
cd "$(dirname "$0")/../.."
host=engine/dm/host
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
lib=$work/libdualsense.a

# For full AddressSanitizer instrumentation use nightly and matching clang.
set --
san=
case "${FEO_SANITIZER:-}" in
    "") ;;
    address) set -- +nightly -Zsanitizer=address; san=-fsanitize=address ;;
    *) echo "Use address with FEO_SANITIZER" >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type staticlib native/dualsense.rs -o "$lib"
clang -O1 -g -Wall -Werror -fsanitize=address,undefined \
    "$host/tests/t_dualsense_mic.c" "$lib" -o "$work/upstream"
"$work/upstream"

# Leave the original implementation intact under distinct reference symbols.
clang $san -O2 -Wall -Werror -mcpu="$cpu" \
    -Dds_usb_mic_state_report=reference_report \
    -Dds_parse_model_uid_vid_pid=reference_model \
    -Dds_parse_box_uid_location=reference_box \
    -Dds_parse_device_uid_location=reference_device \
    -Dds_match_usb_hid=reference_match \
    -c "$host/dualsense_mic_mac.c" -o "$work/reference.o"
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" native/checks/dualsense.rs \
    -C link-arg="$work/reference.o" -C link-arg="$lib" -o "$work/check"
"$work/check"
