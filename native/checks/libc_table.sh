#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
cc=${CC:-clang}

# Keep the reference entries out of the section read by the real importer.
sed 's/"swhle"/"refhle"/g' "$host/hle_table.c" >"$work/reference.c"
cat >"$work/lookup.c" <<'C'
#include "hle.c"
_Static_assert(sizeof(struct tm) <= 64 && _Alignof(struct tm) <= 8, "test UTC storage");
_Static_assert(sizeof(hle_ent) == 16 && _Alignof(hle_ent) == 8, "registration ABI");

const hle_ent *entries(const char *section, unsigned long *bytes) {
    return (const hle_ent *)getsectiondata(DM_HOST_IMAGE, "__DATA", section, bytes);
}
void *lookup(const char *name) {
    const hle_ent *e = hle_find(name);
    return e ? e->fn : NULL;
}
C
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Only data in the archive. Keep it unpadded and instrument the
        # resolver and all tests with matching LLVM releases (e.g. clang-22).
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for unit in reference lookup; do
    "$cc" -O2 -mcpu="$cpu" -I"$host" -Wall -Werror -Wno-unused-function $san \
        -c "$work/$unit.c" -o "$work/$unit.o"
done
rustc --edition 2024 --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/libc_table.rs -o "$work/libc_table.a"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    -Clink-arg="$work/reference.o" -Clink-arg="$work/lookup.o" -Clink-arg="$work/libc_table.a" \
    -Clink-arg=-Wl,-dead_strip,-u,_feo_libc_services native/checks/libc_table.rs -o "$work/test"
TZ=America/Los_Angeles "$work/test"
