#!/bin/sh
# Synthetic host callbacks and mapped ELF metadata, with no game files.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-loader.XXXXXX")
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes -Cdebug-assertions=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
fixture() {
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -DDM_LOG_IMPL -DDM_ARM32_IMPL -DDM_GAME_PROFILE_IMPL \
        native/checks/loader_trials.c "$@"
}
fixture "$host/loader.c" -Wl,-dead_strip -o "$work/reference"
fixture -c -o "$work/fixture.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O - \
        -Clink-arg="$work/fixture.o" -Clink-arg=-Wl,-dead_strip -o "$work/candidate" <<'RS'
#![no_main]
#[allow(dead_code)]
#[path = "native/profile.rs"] mod profile;
#[path = "native/loader.rs"] mod loader;
RS
(
    cd "$work"
    for side in reference candidate; do
        mkdir "$side-dir"
        (
            cd "$side-dir"
            run() {
                status=0
                env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "../$side" "$1" \
                    >>stdout 2>>stderr || status=$?
                if [ "$status" != "$2" ]; then
                    tail -20 stderr >&2
                    echo "loader: $side trial $1 exited $status, expected $2" >&2
                    exit 1
                fi
            }
            run 0 0
            grep -qx complete stdout
            n=1
            while [ "$n" -le 33 ]; do
                run "$n" 91
                n=$((n+1))
            done
            # Only process-specific addresses and TSD IDs vary. The fixture
            # verifies actual slot contents and relative addresses directly.
            sed -E 's/0x[[:xdigit:]]{8,}/ADDRESS/g;s/key numbers .*/key numbers ID/;s/keys [0-9\/]+$/keys ID/' \
                    stderr >normalized
        )
    done
    diff -u reference-dir/stdout candidate-dir/stdout
    diff -u reference-dir/normalized candidate-dir/normalized
)
echo 'Loader matched 256 AArch64/NRO, 224 ARM32 and 240 layout sessions plus 33 fatal diagnostics'
