#!/bin/sh
# Exercise the real session dispatcher, including the Mach-O registration table.
set -eu
cd "$(dirname "$0")/../.."
host=$PWD/engine/dm/host
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}

src=native/checks/services.rs
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        # Use a clang matching Rust nightly via CC or PATH (e.g. llvm@22).
        # Match registration.h: omit redzones on the four entries only.
        # Nightly's sanitize attribute stays in this temporary test crate.
        mkdir "$work/checks"
        src="$work/checks/services.rs"
        cp native/checks/services.rs "$src"
        cp native/service.rs "$work/"
        for unit in bt_service hid_service irs_service; do
            sed 's/^#\[unsafe(link_section = "__DATA,swsf")\]/#[sanitize(address = "off")]\n&/' \
                "native/$unit.rs" > "$work/$unit.rs"
        done
        set -- +nightly -Zsanitizer=address '-Zcrate-attr=feature(sanitize)' ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition=2024 --crate-type=staticlib -Dwarnings -Cpanic=abort \
    -Ccodegen-units=1 -Ctarget-cpu="$cpu" -O "$src" -o "$work/libservices.a"

# The upstream fixture includes the implementations to inspect private state.
# Substitute test-only IRS getters and observe the HID record in its fake mapper.
{
    cat <<'C'
#include "../hle.h"
#include <stddef.h>
_Static_assert(sizeof(sf_req) == 488 && offsetof(sf_req, out) == 268 &&
               offsetof(sf_req, out_len) == 464, "service request ABI");
_Static_assert(sizeof(sf_service_ent) == 16 && _Alignof(sf_service_ent) == 8 &&
               sizeof(hle_transfer_mapping) == 24 && sizeof(hle_readonly_shmem) == 16,
               "service registration and memory ABI");
extern uint32_t test_irs_level(void);
extern size_t test_irs_size(size_t);
static hle_transfer_mapping *jcms;
#define main session_tests
C
    sed -E \
        -e '/^#include "\.\.\/hle_(bt_sv|hid_sv|irs)\.c"/d' \
        -e 's/irs_cameras\[0\]\.function_level/test_irs_level()/g' \
        -e 's/irs_cameras\[([08])\]\.transfer\.size/test_irs_size(\1)/g' \
        -e 's/^([[:space:]]*)\*mapping = (.*jcms_work.*)/\1jcms = mapping; *mapping = \2/' \
        -e 's/hid_jcms_transfer\.address/jcms \&\& jcms->address/g' \
        -e 's/!hid_jcms_transfer\.size/jcms \&\& !jcms->size/g' \
        -e 's/hid_jcms_transfer\.size/jcms->size/g' \
        "$host/tests/t_sf.c"
    cat <<'C'
#undef main
int main(void) {
    unsigned long bytes = 0;
    const uint8_t *table = getsectiondata(DM_HOST_IMAGE, "__DATA", "swsf", &bytes);
    // The dispatcher walks a dense array. An extra C registration, alignment
    // gap or sanitizer redzone would break it even if the symbols all linked.
    if (!table || bytes != 4 * sizeof(sf_service_ent)) {
        fprintf(stderr, "Expected four contiguous service registrations, got %lu bytes\n", bytes);
        return 1;
    }
    return session_tests();
}
C
} > "$work/sessions.c"

set --
if [ "${FEO_SANITIZER:-}" = address ]; then
    set -- -g -fsanitize=address,undefined -fno-sanitize-recover=all
fi
for name in bt btm hid irs; do
    set -- "$@" "-Wl,-u,_feo_${name}_service"
done
"${CC:-clang}" -O1 -mcpu="$cpu" -Wall -Werror -Wno-unused-function -I"$host/tests" -I"$host" \
    "$work/sessions.c" "$work/libservices.a" -Wl,-dead_strip "$@" -o "$work/sessions"
env -i HOME="$work" TMPDIR="$work" PATH="$PATH" "$work/sessions" 2>"$work/log" || { cat "$work/log"; exit 1; }
