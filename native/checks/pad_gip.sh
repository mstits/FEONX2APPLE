#!/bin/sh
# Exercise IOUSBHost descriptor parsing against memory-only USB configurations.
# The same pinned fake device tree, transfers and clock drive both transports.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-gip.XXXXXXXX")
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
case ${FEO_SANITIZER:-} in
    ""|address) ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Retain the upstream doubles and descriptor builders. Expose the opened
# interface to the fixture through its node and allow injected failures.
# Only change visibility on the pinned transport and declare the Rust hooks.
sed -e 's/^static void gippad_/void gippad_/' -e 's/^static io_iterator_t /io_iterator_t /' \
    "$host/pad_gip_mac.h" > "$work/pad_gip_mac.h"
sed -e '/^static int checks, fails;/c\
extern int fault;\
extern dispatch_time_t timer_now_for_abort(void);\
extern CFDictionaryRef test_id_matching(uint64_t entry);
' \
    -e '/^static NSMutable/s/^static //' \
    -e '/^static dispatch_time_t timer_now/s/^static //' \
    -e '/^static int ntimers;/s/^static //' \
    -e '/^static .* \*make_/s/^static //' \
    -e '/^static void advance_timers(/s/^static //' \
    -e '/^static void fire_hotplug(/s/^static //' \
    -e '/^#include "..\/pad_gip_mac.h"/c\
#ifdef REFERENCE\
#define IORegistryEntryIDMatching test_id_matching\
#include "pad_gip_mac.h"\
#endif
' \
    -e '/^\/\/ Front-end slot/,/^\/\/ Config descriptor builders/d' \
    -e '/^static void reset_env(/,/^}/d' \
    -e '/^static TestUSBPipe \*pad_in_pipe(/,$d' \
    -e 's/static \(.* test_[a-z_]*(.*\)/\1/' \
    -e 's/test_log/dm_log/g' \
    -e 's/dm_log(__VA_ARGS__)/dm_log("[dm] " __VA_ARGS__)/' \
    -e '/^        _pipes = /a\
        _node.hostDevice = self;
' \
    -e '/^@interface TestUSBDevice : NSObject/a\
@property io_service_t ownedService;
' \
    -e 's/return io_retain_obj(_node);/if (!_ownedService) _ownedService = io_retain_obj(_node); return _ownedService;/' \
    -e 's/{ _destroyed = YES; }/{ io_release_handle(_ownedService); _ownedService = 0; _destroyed = YES; }/' \
    -e 's/if (_failNext)/if (_failNext || (fault == 1 \&\& _isIn) || (fault == 2 \&\& !_isIn))/' \
    -e 's/return \[NSMutableData dataWithLength:cap\];/return fault == 3 ? nil : [NSMutableData dataWithLength:cap];/' \
    -e 's/    _configured = YES;/    if (fault == 4) return NO; _configured = YES;/' \
    -e 's/return (IONotificationPortRef)(uintptr_t)0x1234;/return fault == 5 ? NULL : (IONotificationPortRef)(uintptr_t)0x1234;/' \
    -e '/NSDictionary \*pm = d\[/a\
    if (fault == 6) return KERN_FAILURE;
' \
    -e '/^    (void)plane;/a\
    if (fault == 7) return KERN_FAILURE;
' \
    -e 's/    _node.openCount++;/    if (fault == 8) return nil; _node.openCount++;/' \
    -e 's/    _pipes = /    if (fault == 9) return nil; _pipes = /' \
    -e 's/uint8_t buf\[64\];/uint8_t buf[64] = {0};/' \
    -e 's/            test_dispatch_async(dispatch_get_main_queue(),/            if (fault == 10) h(kIOReturnAborted, 0); else test_dispatch_after(timer_now_for_abort(), dispatch_get_main_queue(),/' \
    "$host/tests/t_pad_gip_mac.m" > "$work/fakes.m"

# Remap Rust's FFI symbols to exactly the same test doubles. Keep the
# IOUSBHost descriptor walkers, which only look at the synthetic bytes.
sed -e 's/c"IOUSBHostDevice",/c"TestUSBDevice",/' \
    -e 's/c"IOUSBHostInterface",/c"TestUSBInterface",/' \
    -e 's/IORegistryEntryGetChildIterator/test_child_iter/g' \
    -e 's/IOObjectConformsTo/test_conforms/g' \
    -e 's/IOIteratorNext/test_iter_next/g' \
    -e 's/IOObjectRelease/test_obj_release/g' \
    -e 's/IORegistryEntryCreateCFProperty/test_create_prop/g' \
    -e 's/IORegistryEntryIDMatching/test_id_matching/g' \
    -e 's/IOServiceGetMatchingService/test_get_matching_service/g' \
    -e 's/IORegistryEntryGetRegistryEntryID/test_entry_id/g' \
    -e 's/IONotificationPortCreate/test_port_create/g' \
    -e 's/IONotificationPortSetDispatchQueue/test_port_queue/g' \
    -e 's/IONotificationPortDestroy/test_port_destroy/g' \
    -e 's/IOServiceAddMatchingNotification/test_add_match/g' \
    -e 's/dispatch_time(/test_dispatch_time(/g' \
    -e 's/dispatch_after_f/test_dispatch_after_f/g' \
    -e 's/dispatch_async_f/test_dispatch_async_f/g' \
    native/pad_gip.rs > "$work/pad_gip.rs"
grep -q 'c"TestUSBDevice"' "$work/pad_gip.rs"
grep -q 'c"TestUSBInterface"' "$work/pad_gip.rs"
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
mkdir "$work/checks"
cp native/metal_library.rs native/input.rs native/switch2_proto.rs "$work/"
cp native/checks/pad_gip.rs "$work/checks/"
check() {
    san=$1
    shift
    for side in reference rust; do
        define=
        if [ "$side" = reference ]; then define=-DREFERENCE; fi
        "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-unused-function -fobjc-arc -fblocks \
            -I"$host" -I"$host/tests" $define -c "$work/fakes.m" -o "$work/fakes.o"
        rustc "$@" --edition=2024 --cfg feo_host_msl --cfg "$side" -Dwarnings -O \
            -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 "$work/checks/pad_gip.rs" \
            -Clink-arg="$work/fakes.o" -lframework=Foundation -lframework=IOKit -lframework=IOUSBHost \
            -Clink-arg=-Wl,-dead_strip -o "$work/$side"
        if nm -u "$work/$side" | grep -E ' _(IOService|IORegistryEntry|IOIterator|IOObject|IONotificationPort)'; then
            echo 'Found a live IOKit entry point' >&2
            exit 1
        fi
        {
            env -i PATH="$PATH" "$work/$side"
            env -i PATH="$PATH" DM_STICK_DEADZONE_L=0 DM_STICK_DEADZONE_R=50 DM_PAD_LETTERS=1 "$work/$side"
        } > "$work/$side.out"
    done
    cmp "$work/reference.out" "$work/rust.out"
}
if [ "${FEO_SANITIZER:-}" = address ]; then
    # Apple's and rustc's sanitizer runtimes require different ABIs.
    runtime=$("$cc" --print-resource-dir)/lib/darwin
    check -fsanitize=address -Clink-arg="$runtime/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$runtime"
    check "" +nightly -Zsanitizer=address
else
    check ""
fi
echo 'Wired Xbox GIP and XUSB matched 1280 synthetic sessions and 256 paired reconnects, including delayed completions'
