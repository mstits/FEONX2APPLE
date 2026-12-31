#!/bin/sh
# Use LLVM Clang matching nightly Rust for ASan as in native/README.md.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-loader-sdk.XXXXXX")
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes -Cdebug-assertions=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
fixture() {
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        native/checks/loader_sdk.c "$@"
}
fixture -DREFERENCE -Wl,-dead_strip -o "$work/reference"
fixture -c -o "$work/fixture.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O - \
    -Clink-arg="$work/fixture.o" -Clink-arg=-Wl,-dead_strip -o "$work/candidate" <<'RS'
#[allow(dead_code)]
#[path = "native/profile.rs"] mod profile;
#[path = "native/loader.rs"] mod loader;
unsafe extern "C" { fn loader_sdk_compare() -> i32; }
fn main() { assert_eq!(unsafe { loader_sdk_compare() }, 0); }
RS
(
    cd "$work"
    for side in reference candidate; do
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" \
            "./$side" >"$side.txt" 2>"$side.log" || { tail -25 "$side.log" >&2; exit 1; }
    done
    cmp reference.txt candidate.txt
    cmp reference.log candidate.log
)
echo 'Loader SDK matched 768 synthetic sessions covering ordering, versions, NVN, keyboard, languages and cache reset'
