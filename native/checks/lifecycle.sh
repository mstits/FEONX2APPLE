#!/bin/sh
# Give each shutdown path a fresh process. Only the child installs signals
# or calls the process-ending host functions.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    # Set CC to the matching upstream LLVM clang for rustc nightly's ASan.
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

"$cc" -O2 -mcpu="$cpu" $san -Wall -Werror -Wno-unused-function \
    -Ddm_host_shutdown=ref_shutdown -Ddm_host_shutdown_then=ref_then \
    -Ddm_host_has_shell_quit=ref_has_shell -Ddm_term_install=ref_install \
    -Iengine/dm/host -c engine/dm/host/hle_lifecycle.c -o "$work/pinned.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/lifecycle.rs -Clink-arg="$work/pinned.o" -o "$work/check"
env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/check"
