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
. native/checks/loader_fixture.sh
loader_fixture loader_sdk "$@"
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
