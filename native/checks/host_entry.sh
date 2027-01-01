#!/bin/sh
# Compare executable startup in fresh processes. The mock front end calls
# the guest entry on synthetic symbols only, in both SDK ABIs.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-host-entry.XXXXXX")
trap 'rm -r "$work"' EXIT
host=engine/dm/host
cc=${CC:-clang}
cpu=${FEO_CPU:-native}
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -I"$host" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function $san \
        -DDM_GAME_PROFILE_IMPL -DDM_LOG_IMPL -DDM_ARM32_IMPL -Dmain=pinned_main "$@" "$host/main.c"
}
compile -Xclang -fdump-record-layouts-complete -c -o "$work/reference.o" > "$work/layout"
compile -E -dM > "$work/macros"
build() {
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 -O -Dwarnings \
        native/checks/host_entry.rs -Clink-arg=-Wl,-e,_feo_host_main -l framework=CoreFoundation
}
set --
if [ -n "$san" ]; then
    # Apple Clang and nightly Rust use separate sanitizer runtimes. In
    # that case instrument the Rust callbacks with the Rust host below.
    if "$cc" --version | grep -q 'Apple clang'; then
        rt=$("$cc" --print-resource-dir)/lib/darwin
        set -- -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
    else
        set -- +nightly -Zsanitizer=address
    fi
fi
build "$@" -Clink-arg="$work/reference.o" -o "$work/reference"
set --
if [ -n "$san" ]; then set -- +nightly -Zsanitizer=address; fi
build "$@" --cfg feo_entry_rust -o "$work/port"
rustc --edition 2024 -Dwarnings native/checks/host_entry_check.rs -o "$work/check"
cd "$work"
./check
