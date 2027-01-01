#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-submit.XXXXXXXX")
trap 'rm -r "$work"' EXIT
export FEO_CAPTURE_FIXTURE="$work"
export FEO_MSL_TABLE="$PWD/native/checks/gl_host_table.rs"
cpu=${FEO_CPU:-native}
rustc --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" --test native/metal_next_submit.rs -o "$work/capture"
"$work/capture"
rustc --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" --test --cfg feo_host_msl \
    -lframework=Foundation native/checks/metal_next_read.rs -o "$work/read"
if ! MTL_DEBUG_LAYER=1 "$work/read" --exact metal_next_read::tests::event_and_drain_order >"$work/log" 2>&1;then
    cat "$work/log" >&2
    exit 1
fi
grep -q 'test result: ok. 1 passed' "$work/log"
echo "Metal shared events, read failures, command completion and suspend order passed 256 rounds"
