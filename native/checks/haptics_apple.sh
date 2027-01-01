#!/bin/sh
# Drive both implementations with the same pinned fake engines, synthetic
# HID registry, and virtual clock. No registry queries or device writes.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/haptics.XXXXXXXX")
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Retain upstream's real dispatch queues and test doubles. Drop its tests
# of private ObjC ivars. The fixture below uses the exported interface.
sed -e '/^#import "..\/haptics_apple.m"/c\
#include "adapter.h"
' -e '/^static TestHid \*hid_of(/,/^static kern_return_t test_matching_services(.*) {/{ /^static kern_return_t test_matching_services(.*) {/!d; }' \
    -e '/^static void drain(void) {/,/^}/c\
static void drain(void) {\
    dispatch_group_wait(test_jobs, DISPATCH_TIME_FOREVER);\
    assert(!dispatch_group_wait(erm_hid_grp(), DISPATCH_TIME_NOW));\
}
' \
    -e '/^static void expire_retries(/,$d' \
    -e 's/^static \(.* test_[a-z_]*(.*\)/\1/' \
    -e 's/dispatch_get_specific(\&queue)/dispatch_get_specific(mock_key())/' \
    "$host/tests/t_haptics_apple.m" > "$work/fakes.h"
cat > "$work/adapter.h" <<'END'
#define IOServiceMatching mock_dictionary
#ifdef REFERENCE
#define dispatch_async(...) dispatch_group_async(test_jobs, __VA_ARGS__)
#import "haptics_apple.m"
#undef dispatch_async
static const void *mock_key(void) { return &queue; }
#else
static dispatch_queue_t queue;
static const void *mock_key(void) { return (__bridge void *)queue; }
extern dispatch_queue_t mock_queue(void);
extern dispatch_group_t erm_hid_grp(void);
void dm_haptics_apple_teardown(void);
static double now(void) {
    struct timespec t;
    test_clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}
#endif
END
# Redirect the Rust FFI imports to those same doubles, leaving no reference
# to an IOKit function at link time. Expose the two barriers only to tests.
sed -e 's/clock_gettime/test_clock_gettime/g' \
    -e 's/dispatch_time(/test_dispatch_time(/g' \
    -e 's/dispatch_async_f/test_dispatch_async_f/g' \
    -e 's/dispatch_after_f/test_dispatch_after_f/g' \
    -e 's/IOServiceMatching/mock_dictionary/g' \
    -e 's/IOServiceGetMatchingServices/test_matching_services/g' \
    -e 's/IOIteratorNext/test_iterator_next/g' \
    -e 's/IOObjectRelease/test_object_release/g' \
    -e 's/IORegistryEntryGetRegistryEntryID/test_entry_id/g' \
    -e 's/IOHIDDeviceCreate/test_device_create/g' \
    -e 's/IOHIDDeviceGetProperty/test_device_property/g' \
    -e 's/IOHIDDeviceOpen/test_device_open/g' \
    -e 's/IOHIDDeviceClose/test_device_close/g' \
    -e 's/IOHIDDeviceSetReport/test_device_report/g' \
    native/haptics_apple.rs > "$work/adapter.rs"
cat >> "$work/adapter.rs" <<'END'
#[unsafe(no_mangle)]
pub extern "C" fn mock_queue()->Id {active().unwrap().queue.0}
#[unsafe(no_mangle)]
pub extern "C" fn erm_hid_grp()->Id {active().unwrap().writes.0}
END
cp native/haptics_core.rs native/haptics.rs native/metal_library.rs native/checks/haptics_mocks.rs "$work/"
cp native/checks/haptics_apple.rs "$work/trials.rs"
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
build_trials() {
    rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
        --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 "$work/trials.rs"
}
build_trials "$@" --cfg reference -o "$work/reference.a"
build_trials "$@" -o "$work/rust.a"
for side in reference rust; do
    if [ "$side" = reference ]; then
        set -- -DREFERENCE "$host/hle_haptics.c"
    else
        set -- native/haptics_guard.m
    fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fobjc-arc-exceptions -fblocks \
        -I"$host" -I"$work" native/checks/haptics_apple.m "$@" "$work/$side.a" \
        -framework Foundation -framework CoreFoundation -framework AppKit \
        -framework GameController -framework CoreHaptics -Wl,-dead_strip -o "$work/$side"
    nm -u "$work/$side" > "$work/imports"
    if grep -E '(^|[[:space:]])_(IOHID|IOService|IORegistry|IOIterator|IOObject)' "$work/imports"; then
        echo 'Found a live IOKit entry point' >&2
        exit 1
    fi
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i HOME="$PWD" TMPDIR="$PWD" "$work/$side") \
        > "$work/$side.out" 2> "$work/$side.log" || { tail -25 "$work/$side.log"; exit 1; }
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Apple haptics matched 256 synthetic sessions across five HID routes, Core Haptics, sink and lifecycle'
