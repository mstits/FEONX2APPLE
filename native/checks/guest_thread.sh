#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -r "$tmp"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host

# Count only TLS allocations owned by each implementation. The real entry
# assembly dispatches to the Rust fixture's synthetic register callback.
set --
for fn in guest_thread_init guest_thread_set_handle guest_gate_stack guest_gate_top_self dm_gate_nested; do
    set -- "$@" "-D$fn=ref_$fn"
done
clang -O2 -mcpu="$cpu" -Wall -Werror -I"$host" "$@" -Dcalloc=fixture_calloc -Dfree=fixture_free \
    -c "$host/thread.c" -o "$tmp/ref.o"
clang -mcpu="$cpu" -c "$host/entry.S" -o "$tmp/entry.o"
rustc --edition 2024 -O --cfg test -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    native/checks/guest_thread.rs -Clink-arg="$tmp/ref.o" -Clink-arg="$tmp/entry.o" -o "$tmp/check"
env -i HOME="$tmp" TMPDIR="$tmp" "$tmp/check"

# The SDK 22 mutex path must identify a thread by its handle at TLR+0x110.
rustc --edition 2024 -O -Dwarnings --crate-type=staticlib -Cpanic=abort -Ctarget-cpu="$cpu" \
    native/guest_thread.rs -o "$tmp/libthread.a"
clang -O1 -mcpu="$cpu" -Wall -Werror -Wno-unused-function -DDM_TEST_THREAD_ENTER -DDM_TEST_REAL_THREAD \
    -I"$host" "$host/tests/t_arbitrate_lock.c" "$host/tests/t_condvar_stub.c" "$tmp/libthread.a" -o "$tmp/arbitrate"
env -i HOME="$tmp" TMPDIR="$tmp" "$tmp/arbitrate" >"$tmp/log" 2>&1 || { tail -20 "$tmp/log"; exit 1; }
tail -1 "$tmp/log"
