#!/bin/sh
# Exercise real Mach-O registrations and the same synthetic callbacks against
# the pinned dispatcher and its Rust replacement in separate processes.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Keep duplicate entries in the same array to make their order independent
# of the linker. The section uses the production alignment and ABI.
"$cc" -O2 -mcpu="$cpu" $san -I"$host" -Wall -Werror -Wno-unused-function \
    -x c -c - -o "$work/fixture.o" <<'C'
#include "hle.h"
#include <assert.h>
_Static_assert(OBS_MAX == 31 && sizeof(hle_ent) == 16, "host ABI");
struct dm_flags g_flag;
pthread_key_t g_key18;
void dm_gate_nested(uint64_t sp) { abort(); }
void dm_thread_returned(void) { abort(); }
void init_dispatch_test(void) {
    assert(!pthread_key_create(&g_key18, NULL));
    g_flag.imports = 1;
}
uint64_t probe_first(void) { return 1; }
uint64_t probe_other(void) { return 2; }
DM_REGISTER("swhle", hle_ent, probes[], {
    {"repeat", probe_first}, {"repeat", probe_other},
    {"glProbe", probe_first}, {"glExact", probe_first}, {"_glExact", probe_other},
    {"glZ", probe_other}, {"glA", probe_first}, {"glabc", probe_other},
    {"gl2", probe_other}, {"gl", probe_first}, {"\xff\x80", probe_other}
});
C
"$cc" -mcpu="$cpu" -c "$host/entry.S" -o "$work/entry.o"
"$cc" -O2 -mcpu="$cpu" $san -I"$host" -Wall -Werror -Wno-unused-function \
    -c "$host/hle.c" -o "$work/reference.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib -Ccodegen-units=1 native/dispatch.rs -o "$work/native.a"
ulimit -c 0
for side in reference native; do
    if [ "$side" = reference ]; then
        obj=$work/reference.o
    else
        obj=$work/native.a
    fi
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/dispatch.rs -Clink-arg="$work/fixture.o" -Clink-arg="$obj" \
        -Clink-arg="$work/entry.o" -Clink-arg=-Wl,-dead_strip -o "$work/$side"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" "$side" \
        >"$work/$side.out" 2>"$work/$side.log" || {
            tail -24 "$work/$side.log" >&2; exit 1;
        }
    test "$(grep -c '^\[dm\] UNIMPL ' "$work/$side.log")" -eq 200
    grep -q '^\[dm\] stubs=4096$' "$work/$side.log"
    grep -q '^\[dm\] import _glProbe -> probe_first$' "$work/$side.log"
done
cmp "$work/reference.log" "$work/native.log"
cmp "$work/reference.out" "$work/native.out"
cat "$work/native.out"
