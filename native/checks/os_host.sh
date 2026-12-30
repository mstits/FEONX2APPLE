#!/bin/sh
# Exercise both implementations through their published ABI. Redirect only
# their Mach clock imports, so callbacks, threads and libSystem keep real time.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
feature=
section=
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]'
        section='#[sanitize(address = "off")]'
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

compile() {
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" -c "$@"
}
compile "$host/hle_bigstack.c" -o "$work/stack.o"
compile -x c - -o "$work/reference.o" <<'C'
#define DM_GAME_PROFILE_IMPL
#include "hle.h"
#include <mach/mach_time.h>
int test_mach_timebase_info(mach_timebase_info_t);
uint64_t test_mach_absolute_time(void);
#define mach_timebase_info test_mach_timebase_info
#define mach_absolute_time test_mach_absolute_time
#include "hle_os.c"
C

# The clock's thread-local state is shared with the C yield path. Access it
# through the pinned declarations, including from newly created threads.
compile -x c - -o "$work/stubs.o" <<'C'
#define DM_GAME_PROFILE_IMPL
#include "hle.h"
__thread _Atomic int dm_host_work;
void test_host_work(int work) { dm_host_work = work; }
uint64_t test_reads(void) { return dm_clock_reads; }
uint64_t test_tick(unsigned index) { return dm_clock_ticks[index]; }
const dm_game_t *dm_game_cur(void) {
    static const dm_game_t profile = { .env = "SOURCE=profile A=1 A=2 PREFIX=short PREFIX_PLUS=long EMPTY= MORE=a=b" };
    return &profile;
}
C

pairs=$(awk 'BEGIN {for(i=0;i<256;i++) printf " K%d=v%d",i,i*17}')
compare() {
    side=$1
    shift
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/os_host.rs -Clink-arg="$work/stubs.o" -Clink-arg="$work/stack.o" \
        -Clink-arg=-Wl,-dead_strip -o "$work/$side"
    for mode in apple identity ratio zero; do
        case "$mode" in
            apple) set -- DM_DETCLOCK=16666667 ;;
            identity) set -- DM_DETCLOCK=0x400 ;;
            ratio) set -- DM_DETCLOCK=0 ;;
            zero) set -- ;;
        esac
        if [ "$mode" != apple ]; then
            set -- "$@" "DM_GAME_ENV=  bad SOURCE=override A=1   A=2 PREFIX=short PREFIX_PLUS=long EMPTY= MORE=a=b${pairs}  "
        fi
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$@" "$work/$side" "$mode" \
            > "$work/$side.$mode.out" 2> "$work/$side.$mode.log" || {
                tail -8 "$work/$side.$mode.log" >&2
                exit 1
            }
    done
}
compare reference "$@" -Clink-arg="$work/reference.o"

awk -v section="$section" '
    /^[[:space:]]*fn (mach_timebase_info|mach_absolute_time)\(/ {
        split($2, parts, "("); print "#[link_name = \"test_" parts[1] "\"]"
    }
    /^#\[unsafe\(link_section/ { print section }
    { print }
' native/os_host.rs > "$work/os_host.rs"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/os.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[allow(dead_code)] #[path="$PWD/native/profile.rs"] mod profile;
#[path="$work/os_host.rs"] mod os_host;
RS
compare port "$@" -Clink-arg="$work/os.a" -Clink-arg=-Wl,-u,_feo_os_services,-u,_feo_entropy_services
for mode in apple identity ratio zero; do
    cmp "$work/reference.$mode.out" "$work/port.$mode.out"
    cmp "$work/reference.$mode.log" "$work/port.$mode.log"
done
echo 'OS host matched C in 256 trials for each of four timebases, including collision runs, guest clocks, TLS and libc services'
