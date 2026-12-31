#!/bin/sh
# Compare registration, both hooks and all NVN dirty APIs against the engine.
# Interpose only on these objects. No guest, kernel page changes or signals.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
host="$PWD/engine/dm/host"
nvn="$PWD/engine/dm/gfx/nvn"
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$host" -I"$nvn" "$@"
}
compile $san -Dmprotect=test_mprotect -Dvm_region_64=test_vm_region_64 \
    -Dmach_absolute_time=test_mach_absolute_time -Dmach_timebase_info=test_mach_timebase_info \
    -c "$nvn/nvn_dirty.c" -o "$work/ref.o"
compile $san native/checks/nvn_dirty.c "$work/ref.o" -o "$work/reference"
compile -DFEO_HOST -c native/checks/nvn_dirty.c -o "$work/fixture.o"
awk '
    /^[[:space:]]*fn (mprotect|mach_timebase_info|mach_absolute_time|vm_region_64)\(/ {
        split($2, parts, "("); print "#[link_name = \"test_" parts[1] "\"]"
    }
    { print }
' native/nvn_dirty.rs > "$work/port.rs"
# Simulate a signal pausing one writer after it claims a slot. A full
# ring of publications must request a rescan and then resume normally.
cat >>"$work/port.rs" <<'RS'
#[unsafe(no_mangle)]
extern "C" fn test_lapped_writer() {
    assert!(!write_protected(0));
    static RING: Log = Log::new();
    for trial in 0..256 {
        let ticket = RING.head.fetch_add(1, Release);
        let i = ticket as usize % ENTRIES;
        assert!(!RING.publishing[i].swap(true, Acquire));
        let e = &RING.entries[i];
        e.seq.store(0, Relaxed);
        for k in 1..=ENTRIES { RING.record(k); }
        assert_eq!(e.seq.load(Acquire), 0);
        e.page.store(trial, Relaxed);
        e.seq.store(ticket + 1, Release);
        RING.publishing[i].store(false, Release);
        let mut cursor = ticket + ENTRIES as u64;
        let mut out = 0;
        assert_eq!(unsafe { RING.take(&mut cursor, &mut out, 1) }, -1);
        assert_eq!(cursor, RING.head.load(Acquire));
        RING.record(trial + 100);
        assert_eq!(unsafe { RING.take(&mut cursor, &mut out, 1) }, 1);
        assert_eq!(out, trial + 100);
    }
}
RS
# Each side links its own sanitizer runtime, never two runtimes together.
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/dirty.rs"] mod dirty;
#[path="$work/port.rs"] mod nvn_dirty;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'NVN dirty tracker matched 256 synthetic sessions, ring and VA overflow, pool reuse and concurrent hooks'
