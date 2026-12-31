#!/bin/sh
# Compare both implementations through the public C ABI in separate processes.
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
"$cc" -O2 -mcpu="$cpu" $san -I"$host" -Wall -Werror -Wno-unused-function \
    -x c -c - -o "$work/fixture.o" <<'C'
#include "dm.h"
#include <mach/mach.h>
#include <mach/mach_vm.h>

int count_permissions(void *ptr) {
    mach_vm_address_t at = (uintptr_t)ptr;
    mach_vm_size_t size;
    vm_region_basic_info_data_64_t info;
    mach_msg_type_number_t count = VM_REGION_BASIC_INFO_COUNT_64;
    mach_port_t object = MACH_PORT_NULL;
    kern_return_t kr = mach_vm_region(mach_task_self(), &at, &size,
        VM_REGION_BASIC_INFO_64, (vm_region_info_t)&info, &count, &object);
    if (object != MACH_PORT_NULL) mach_port_deallocate(mach_task_self(), object);
    return kr == KERN_SUCCESS && at <= (uintptr_t)ptr ? info.protection : -1;
}
C
"$cc" -O2 -mcpu="$cpu" $san -I"$host" -Wall -Werror -Wno-unused-function \
    -c "$host/hle_count.c" -o "$work/reference.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib -Ccodegen-units=1 native/count.rs -o "$work/native.a"
ulimit -c 0
for side in reference native; do
    obj=$work/reference.o
    if [ "$side" = native ]; then obj=$work/native.a; fi
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/count.rs -Clink-arg="$work/fixture.o" -Clink-arg="$obj" \
        -Clink-arg=-Wl,-dead_strip -o "$work/$side"
    (cd "$work"; env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" \
        "./$side" >"$side.out")
done
cmp "$work/reference.out" "$work/native.out"
echo 'HLE counts matched 256 import wrappers, 256 SVC numbers, 2,048 concurrent calls, RX sealing and process exit'
