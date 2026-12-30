#!/bin/sh
# Use the same synthetic clocks in the C and Rust services. Only redirect
# imports in the tested module, leaving libSystem and CoreFoundation alone.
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
        # As in registration.h, the resolver needs a dense array of entries.
        section='#[sanitize(address = "off")]'
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Map the short handler names to the full SDK names in the pinned source.
awk -F '"' '/^HLE_FORCE\(/ { name=$2 }
    match($0,/h_time_[A-Za-z0-9_]+,/) { print substr($0,RSTART+7,RLENGTH-8), name }
' "$host/hle_time.c" > "$work/names"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    -c "$host/hle_bigstack.c" -o "$work/bigstack.o"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    -x c -c - -o "$work/time.o" <<'C'
#include "hle.h"
#include <CoreFoundation/CoreFoundation.h>
#include <time.h>
uint64_t test_clock_gettime_nsec_np(clockid_t);
int test_clock_gettime(clockid_t, struct timespec *);
time_t test_time(time_t *);
#define clock_gettime_nsec_np test_clock_gettime_nsec_np
#define clock_gettime test_clock_gettime
#define time test_time
#include "hle_time.c"
C

# t_time.c inlines hle_time.c to test several internal helpers. Export the
# corresponding Rust functions in this temporary build for those calls.
awk -v section="$section" '
    BEGIN {
        export["snapshot"]="Snapshot"; export["steady_point"]="SteadyNow"
        export["span_between"]="SpanBetween"; export["user_difference"]="UserDiff"
        export["mono_timespec"]="mono_timespec"
    }
    /^[[:space:]]*fn (clock_gettime_nsec_np|clock_gettime|time)\(/ {
        split($2, parts, "("); print "#[link_name = \"test_" parts[1] "\"]"
    }
    /^unsafe extern "C" fn / {
        split($5, parts, "(")
        if (parts[1] in export) print "#[unsafe(export_name = \"h_time_" export[parts[1]] "\")]"
    }
    /^#\[unsafe\(link_section/ { print section }
    { print }
' native/time_service.rs > "$work/time_service.rs"
cat >> "$work/time_service.rs" <<'RS'
#[unsafe(no_mangle)]
unsafe extern "C" fn test_location(tz: *const c_char, out: *mut u8) -> i32 {
    let Some(name) = (unsafe { location_name_from_tz(tz) }) else { return 0 };
    unsafe { out.copy_from_nonoverlapping(name.as_ptr(), name.len()) };
    1
}
RS
awk -v section="$section" '/#\[unsafe\(link_section/ { print section } { print }' \
    native/libc_table.rs > "$work/libc_table.rs"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/time.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$work/libc_table.rs"] mod libc_table;
#[path="$work/time_service.rs"] mod time_service;
RS

run() {
    label=$1
    shift
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/time_service.rs -Clink-arg="$work/bigstack.o" \
        -Clink-arg=-Wl,-dead_strip -l framework=CoreFoundation -o "$work/$label"
    for mode in utc dst fixed; do
        case "$mode" in
            utc) set -- TZ=UTC ;;
            dst) set -- TZ=America/New_York ;;
            fixed) set -- TZ=UTC DM_FIXED_TIME=0x6553f100 ;;
        esac
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$@" \
            "$work/$label" "$work/names" > "$work/$label.$mode.out" 2>"$work/$label.$mode.log" || {
                tail -15 "$work/$label.$mode.log" >&2; exit 1;
            }
    done
}
run reference "$@" -Clink-arg="$work/time.o"
run native "$@" -Clink-arg=-Wl,-u,_feo_time_services -Clink-arg="$work/time.a"
for mode in utc dst fixed; do
    for suffix in out log; do
        cmp "$work/reference.$mode.$suffix" "$work/native.$mode.$suffix"
    done
done

# Retain the upstream assertions, clock samples, forks and guest stubs.
sed -n '/^typedef struct .*CalendarTime;/p; /^typedef struct .*CalendarAdditionalInfo;/p;
    /^static const int64_t steady_epoch_s/p; /^enum { LOCATION_NAME_SIZE/p' \
    "$host/hle_time.c" > "$work/bridge.h"
cat >> "$work/bridge.h" <<'C'
Result h_time_Snapshot(uint8_t *);
Result h_time_SteadyNow(uint8_t *);
int h_time_mono_timespec(int64_t *);
unsigned h_time_SpanBetween(int64_t *, const uint8_t *, const uint8_t *);
int64_t h_time_UserDiff(const uint8_t *, const uint8_t *);
int test_location(const char *, char *);
#define location_name_from_tz test_location
int test_clock_gettime(clockid_t id, struct timespec *out) { return clock_gettime(id, out); }
C
sed -e 's/^static uint64_t test_clock_gettime_nsec_np/uint64_t test_clock_gettime_nsec_np/' \
    -e 's/^static time_t test_time/time_t test_time/' \
    -e 's|#include "../hle_time.c"|#include "bridge.h"|' \
    "$host/tests/t_time.c" > "$work/t_time.c"
set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
    set -- -fsanitize=address,undefined -fno-sanitize-recover=all -fno-sanitize-link-runtime \
        "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
fi
"$cc" -Wall -Werror -Wno-unused-function -O1 -mcpu="$cpu" -I"$host/tests" -I"$host" \
    "$work/t_time.c" "$work/time.a" -Wl,-dead_strip,-u,_feo_time_services,-u,_feo_libc_services \
    -framework CoreFoundation "$@" -o "$work/t_time"
env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" TZ=UTC "$work/t_time" \
    > "$work/log" 2>&1 || { tail -40 "$work/log" >&2; exit 1; }
tail -1 "$work/log"
echo 'Time service matched 256 ordinary and 256 guarded trials each in UTC, New York and fixed time'
