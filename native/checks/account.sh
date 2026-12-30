#!/bin/sh
# Use synthetic local profiles, an isolated save directory and a mock picker.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
san=
feature=
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        # Use CC matching nightly's LLVM (e.g. llvm@22). As in registration.h,
        # keep the service table contiguous without sanitizer redzones.
        set -- +nightly -Zsanitizer=address
        san=-fsanitize=address
        feature='#![feature(sanitize)]'
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

build() {
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings
}
run() {
    env -i PATH=/usr/bin:/bin HOME="$work" CFFIXED_USER_HOME="$work" TMPDIR="$work" \
        DM_SAVE="$work/save" "$@" 2>"$work/log" || { tail -20 "$work/log" >&2; exit 1; }
}

# Both upstream fixtures include hle_account.c to call private implementations.
# Keep the UID/handle definitions, and derive typed calls to the matching Rust
# entries from the pinned HLE_FORCE declarations. The differential test below
# independently checks the actual section records, including name and reason.
{
    sed '/^#define RES_ACC_CANCELED/q' "$host/hle_account.c"
    cat <<'HEADER'
extern const hle_force_ent feo_account_services[41];
extern void dm_account_teardown(void);
extern unsigned parse_open_users(const char *);
HEADER
    awk -v names="$work/names" '
        /^HLE_FORCE\(/ {
            while (!index($0, "{")) { if (getline part <= 0) exit 1; $0 = $0 " " part }
            split($0, desc, "\"")
            sub(/^HLE_FORCE\("[^"]+", *"[^"]+", */, "")
            sub(/\) *\{.*/, "")
            split($0, signature, /, */)
            label = signature[2]
            sub(/^[^,]+, *[^,]+, */, "")
            printf "#define %s ((%s (*)(%s))feo_account_services[%d].fn)\n", label, signature[1], $0, n++
            printf "%s\t%s\t%s\n", substr(label, 7), desc[2], desc[4] > names
        }
        END { if (n != 41) exit 1 }' "$host/hle_account.c"
} >"$work/services.h"

for unit in hle_bigstack hle_account; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$host/$unit.c" -o "$work/$unit.o"
done
build "$@" --crate-type=staticlib native/account_users.rs -o "$work/users.a"
compare() {
    side=$1
    shift
    build "$@" native/checks/account.rs -Clink-arg="$work/hle_bigstack.o" \
        -Clink-arg=-Wl,-dead_strip -o "$work/$side"
    run "$work/$side" "$work/names" >"$work/$side.out"
    mv "$work/log" "$work/$side.log"
}
compare reference "$@" -Clink-arg="$work/hle_account.o" -Clink-arg="$work/users.a"

src="$PWD/native/account.rs"
if [ -n "$san" ]; then
    sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" >"$work/account.rs"
    src="$work/account.rs"
fi
build "$@" --crate-type=staticlib -Ccodegen-units=1 - -o "$work/account.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$PWD/native/account_users.rs"] mod account_users;
#[path="$src"] mod account;
#[unsafe(no_mangle)]
unsafe extern "C" fn parse_open_users(s: *const core::ffi::c_char) -> u32 {
    unsafe { account::parse_open_users(s) }
}
RS
compare rust "$@" -Clink-arg=-Wl,-u,_feo_account_services -Clink-arg="$work/account.a"
test -s "$work/rust.out"
cmp "$work/reference.out" "$work/rust.out"
cmp "$work/reference.log" "$work/rust.log"

for trial in t_account t_account_save; do
    set --
    if [ "$trial" = t_account_save ]; then set -- "$host/tests/t_fs_stub.c" "$host/save_sync.c"; fi
    if [ -n "$san" ]; then
        rt=$(rustc +nightly --print target-libdir)
        set -- "$@" -fsanitize=address -fno-sanitize-link-runtime \
            "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
    fi
    sed 's|^#include "../hle_account.c"|#include "services.h"|' "$host/tests/$trial.c" >"$work/$trial.c"
    "$cc" -mcpu="$cpu" -O1 -Wall -Werror -Wno-unused-function -I"$host" -I"$host/tests" \
        "$work/$trial.c" "$work/hle_bigstack.o" "$@" "$work/account.a" -o "$work/$trial"
    run "$work/$trial"
done
echo 'Account service: 41 handlers, 256 ordinary and 256 guarded account sessions matched C'
