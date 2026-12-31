#!/bin/sh
# Exercise the pinned SVC fixture and both sets of entry points on one
# process-local synthetic module. The installed host isn't modified.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    # Apple Clang and nightly Rust use different ASan runtimes. Instrument
    # the Rust module under test and keep the pinned C harness separate.
    address) set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
exports='process_handle fake_rtld rtld_base rtld_size rtld_query code_prepare view_source_ok view_add view_remove sync_all mod_modules teardown'
{
    printf '%s\n' '#include "hle.h"' '#include "code_write.h"'
    sed -n '/^const BRIDGE: .*r#"$/,/^"#;$/ { /^const BRIDGE:/d; /^"#;$/d; p; }' installer/src/exl.rs
    for sym in $exports; do echo "#define dm_exl_$sym original_$sym"; done
    echo '#include "hle_exl.c"'
    for sym in $exports; do echo "#undef dm_exl_$sym"; done
    echo "void dm_exl_teardown(void);"
    sed -e '/^#include "..\/hle_exl.c"/d' \
        -e 's/^int main(void) {/static int pinned_svc_checks(void) {/' \
        -e 's@/tmp/t_exl_XXXXXX@./t_exl_XXXXXX@' \
        -e '/puts("exlaunch HLE/i\
            dm_exl_teardown();
' "$host/tests/t_exl.c"
    cat native/checks/exl.c
} >"$work/check.c"
cat >"$work/check.rs" <<RS
#[path = "$PWD/native/exl.rs"]
mod exl;
unsafe extern "C" {fn exl_compare()->i32;}
fn main(){assert_eq!(unsafe{exl_compare()},0);}
RS
"$cc" -O1 -Wall -Werror -Wno-unused-function -I"$host/tests/memory_profile" \
    -I"$host/tests" -I"$host" -c "$work/check.c" -o "$work/check.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    "$work/check.rs" -Clink-arg="$work/check.o" -lframework=CoreFoundation -o "$work/check"
(
    cd "$work"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin ./check 2>check.log || { tail -30 check.log >&2; exit 1; }
)
