#!/bin/sh
# Link the upstream assertions and an independently named copy of the C report
# with the Rust implementation. The original module_t defines the test records.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
{
    sed -e 's@^#include "../hle_mods.c"@#include "hle.h"\n#include <sys/stat.h>@' \
        -e 's/^int main(void)/int upstream_checks(void)/' \
        -e 's/return g_dir;/return *g_dir ? g_dir : NULL;/' "$host/tests/t_mods.c"
    cat <<'C'
#define dm_mods_report reference_report
#include "hle_mods.c"
#undef dm_mods_report
_Static_assert(sizeof(module_t) == 2616 && _Alignof(module_t) == 8, "module layout");
_Static_assert(offsetof(module_t, name) == 0 && offsetof(module_t, dir) == 16 &&
               offsetof(module_t, build_id) == 2320 && offsetof(module_t, nro) == 2456, "module fields");

void setup_case(unsigned i) {
    strlcpy(g_dir, i % 17 ? "." : "", sizeof g_dir);
    module(0, "main", ".", i % 13 ? "abcde012" : "");
    module(1, "sdk", "plugin", "DECAF");
    module(2, "skip", NULL, "");
    module(3, "empty", "missing", "");
    g_nmod = i % 5;
    test_mods[0].nro = i % 9 == 0;
    test_mods[1].nro = i % 7 == 0;
    g_found = i % 11 != 0;
    g_safe = i & 1;
    g_master = i % 6 != 0;
    g_ncheats = i % 3 ? i % 41 : 40;
    static char names[40][32];
    for (int j = 0; j < g_ncheats; ++j) {
        snprintf(names[j], sizeof names[j], "row-%%-%u-%d", i, j);
        g_cheats[j].name = names[j];
        g_cheats[j].kind = i % 3 ? (i + j) % 4 : 0;
        g_cheats[j].on = i % 3 ? (i + j) % 5 != 0 : 1;
    }
}

const char *report(int reference) {
    g_log[0] = 0;
    if (reference) reference_report(); else dm_mods_report();
    return g_log;
}
C
} >"$work/fixture.c"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function \
    -I"$host/tests/memory_profile" -I"$host" -c "$work/fixture.c" -o "$work/fixture.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/mod_overlays.rs -Clink-arg="$work/fixture.o" -o "$work/check"
(cd "$work" && env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" ./check)
