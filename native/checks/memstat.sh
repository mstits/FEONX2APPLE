#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -r "$tmp"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host

# Drive the reference's real enumeration logic with our own Mach replies.
# Expose the CPU worker for three simulated seconds, then close its stream.
sed '/^static void \*thrcpu_thread/,/^}/ {
    s/^static void \*thrcpu_thread/void *ref_thrcpu_thread/
    s/for (;;)/for (int round = 0; round < 3; ++round)/
    s/sleep(iv);/(void)iv;/
    /^    return NULL;/s/return NULL;/fclose(f); return NULL;/
}
s/pthread_create(\&th, NULL, thrcpu_thread/pthread_create(\&th, NULL, ref_thrcpu_thread/' "$host/memstat.m" > "$tmp/ref.m"
set --
for fn in task_info vm_region_recurse_64 task_threads thread_info mach_port_deallocate vm_deallocate pthread_from_mach_thread_np; do
    set -- "$@" "-D$fn=fixture_$fn"
done
for fn in dm_memstat_walk_interval dm_memstat_dump_at dm_memstat_should_dump dm_memstat_dump_regions dm_memstat_sample dm_vm_census dm_diag_samplers_start; do
    set -- "$@" "-D$fn=ref_$fn"
done
clang -O2 -mcpu="$cpu" -Wall -Werror -fobjc-arc -I"$host" "$@" -c "$tmp/ref.m" -o "$tmp/ref.o"
rustc --edition 2024 -O -Dwarnings --cfg test -Cpanic=abort -Ctarget-cpu="$cpu" \
    native/checks/memstat.rs -Clink-arg="$tmp/ref.o" -lframework=Foundation -o "$tmp/check"
env -i HOME="$tmp" TMPDIR="$tmp" "$tmp/check" "$tmp"

# Also check the actual VM, dyld submaps, Metal singleton and one-shot dump.
rustc --edition 2024 -O -Dwarnings --crate-type=staticlib -Ccodegen-units=1 -Cpanic=abort -Ctarget-cpu="$cpu" \
    native/memstat.rs -o "$tmp/libmemstat.a"
for name in t_memstat t_crash_diag; do
    set --
    if [ "$name" = t_crash_diag ]; then
        set -- "$host/tests/t_altstack_stub.c" "$host/crash.c" -Wl,-u,_dm_diag_samplers_start
    fi
    clang -O1 -mcpu="$cpu" -Wall -Werror -Wno-unused-function -fobjc-arc -I"$host" \
        "$host/tests/$name.m" "$@" "$tmp/libmemstat.a" -framework Foundation -framework Metal -o "$tmp/$name"
    env -i HOME="$tmp" TMPDIR="$tmp" "$tmp/$name" 2>"$tmp/log" || { tail -15 "$tmp/log"; exit 1; }
done
