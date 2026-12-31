#!/bin/sh
# No live probes. Substitute the fixture's data-only stand-ins for all VM,
# pthread, Mach and cache-control calls on both sides of the comparison.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/probe.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    # Apple Clang and Rust nightly ship incompatible ASan runtimes.
    # Instrument the Rust implementation, leaving the C oracle unchanged.
    address) set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for name in dladdr mmap mprotect sys_icache_invalidate vm_read_overwrite mach_vm_region \
    mach_vm_remap pthread_create pthread_detach usleep mach_thread_self task_threads \
    thread_suspend thread_resume thread_get_state mach_port_deallocate vm_deallocate
do
    printf '#define %s fake_%s\n' "$name" "$name" >> "$work/mock_calls.h"
    echo "/^    fn $name(/i\\
    #[link_name = \"fake_$name\"]" >> "$work/mock.sed"
done
sed -f "$work/mock.sed" native/probe.rs > "$work/probe.rs"
sed -f "$work/mock.sed" native/nvn_dirty.rs > "$work/nvn_dirty.rs"
cp native/dirty.rs "$work/dirty.rs"
grep -q 'link_name = "fake_mprotect"' "$work/nvn_dirty.rs"
test "$(grep -c 'link_name = "fake_' "$work/probe.rs")" -eq 17
"$cc" -mcpu="$cpu" -O2 -Wall -Werror -I"$work" -Iengine/dm/host -Iengine/dm/gfx/nvn \
    -c native/checks/probe.c -o "$work/fixture.o"
cat > "$work/main.rs" <<'RS'
mod dirty;
mod nvn_dirty;
mod probe;
unsafe extern "C" { fn probe_compare() -> i32; }
fn main() { assert_eq!(unsafe { probe_compare() }, 0); }
RS
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    "$work/main.rs" -Clink-arg="$work/fixture.o" -o "$work/check"
(
    cd "$work"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" ./check || {
        tail -15 ./*.log >&2
        exit 1
    }
    test "$(grep -c ' FATAL ' ref.log)" -eq 10
    test "$(grep -c ' POLL thread ' ref.log)" -eq 16
    test "$(grep -c ' atrace .* (range ' ref.log)" -eq 64
    grep -q 'FrameHeap .*synthetic arena' ref.log
    grep -q 'used 1 blocks 0x30 bytes, alignment pads 0x2' ref.log
    cmp ref.dump rust.dump
    cmp ref.bin rust.bin
    cmp ref.log rust.log
)
echo 'Probe matched 768 trap contexts, 335 access faults, 2048 store trials, 520 polling reads and 10 error cases. Passed 256 traced NVN writes.'
