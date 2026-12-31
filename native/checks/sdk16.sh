#!/bin/sh
# Resolve all SDK 16 services via the same linker section used by the loader.
# Substitute timers only in these units so no process-wide hooks are needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-sdk16.XXXXXX")
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cc=${CC:-clang}
cpu=${FEO_CPU:-native}
set --
feature=
section=
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san=-fsanitize=address
        feature='#![cfg_attr(candidate,feature(sanitize))]'
        section='#[sanitize(address = "off")]'
        set -- +nightly -Zsanitizer=address --cfg sdk16_asan ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
awk -F '"' '/^HLE_FORCE\(/ && match($0,/h_[[:alnum:]_]+,/) {
    print substr($0,RSTART,RLENGTH-1),$2
}' "$host/hle_sdk16.c" >"$work/names"
awk -v section="$section" '
    /^    fn (time|pthread_create|pthread_detach|nanosleep|dispatch_after_f)\(/ {
        split($2, parts, "("); print "#[link_name = \"test_" parts[1] "\"]"
    }
    /^#\[unsafe\(link_section/ {print section}
    {print}
' native/sdk16.rs >"$work/sdk16.rs"
"$cc" -O2 $san -mcpu="$cpu" -Wall -Werror -Wno-unused-function -I"$host" \
    -DDM_GAME_PROFILE_IMPL -c "$host/hle_bigstack.c" -o "$work/bigstack.o"
"$cc" -O2 $san -mcpu="$cpu" -Wall -Werror -Wno-unused-function -I"$host" \
    -Wno-frame-address -DDM_GAME_PROFILE_IMPL -x c -c - -o "$work/reference.o" <<'C'
#include "hle.h"
#include <time.h>
#include <dispatch/dispatch.h>
#include <pthread.h>
_Static_assert(sizeof(module_t) == 2616 && offsetof(module_t, build_id) == 2320, "module ABI");
time_t test_time(time_t *);
int test_pthread_create(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
int test_pthread_detach(pthread_t);
int test_nanosleep(const struct timespec *, struct timespec *);
void test_dispatch_after_f(dispatch_time_t, dispatch_queue_t, void *, dispatch_function_t);
#define time test_time
#define pthread_create test_pthread_create
#define pthread_detach test_pthread_detach
#define nanosleep test_nanosleep
#define dispatch_after_f test_dispatch_after_f
#include "hle_sdk16.c"
C
run(){
    label=$1
    shift
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        -Clink-arg="$work/bigstack.o" -Clink-arg=-Wl,-dead_strip - -o "$work/$label" <<RS
$feature
#[allow(dead_code)] #[path="$PWD/native/profile.rs"] mod profile;
#[cfg(candidate)] #[path="$PWD/native/control_path.rs"] mod control_path;
#[cfg(candidate)] #[path="$PWD/native/force.rs"] mod force;
#[cfg(candidate)] #[path="$work/sdk16.rs"] mod sdk16;
#[path="$PWD/native/checks/sdk16.rs"] mod checks;
fn main(){checks::run()}
RS
    for mode in raw header abort abort_result abort_verbose; do
        dir="$work/$label.$mode"
        mkdir "$dir"
        cp "$work/names" "$dir/"
        set --
        if [ "$mode" = raw ]; then set -- DM_SHARED_FONT=custom.ttf DM_VSYNC_HZ=77.5; fi
        (cd "$dir" && env -i PATH=/usr/bin:/bin HOME="$dir" TMPDIR="$dir" TZ=UTC \
            DM_CONTROL_NACP=control.nacp DM_FONT_DIR=. DM_SYSTEM_DIR=system "$@" \
            "$work/$label" "$mode" >out 2>log) || { tail -15 "$dir/log" >&2;exit 1; }
        sed -E 's/call site sdk\+0x[0-9a-f]+/call site sdk/' "$dir/log" >"$dir/normalized"
    done
}
run reference "$@" -Clink-arg="$work/reference.o"
run native "$@" --cfg candidate -Clink-arg=-Wl,-u,_feo_sdk16_services
for mode in raw header abort abort_result abort_verbose; do
    for file in out normalized; do
        cmp "$work/reference.$mode/$file" "$work/native.$mode/$file"
    done
done
echo 'SDK 16 matched 80 callbacks, 256 trials each with raw and wrapped fonts, reader events, vsync and abort diagnostics'
