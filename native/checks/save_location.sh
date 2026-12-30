#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -r "$tmp"' EXIT
host=engine/dm/host
cpu=${FEO_CPU:-native}
set --
for fn in front_save_sync_fetch front_save_sync_store front_save_backup_exclude; do
    set -- "$@" "-D$fn=ref_$fn"
done
clang -Wall -Werror -fobjc-arc -fblocks -mcpu="$cpu" -O2 "$@" -c "$host/save_sync_apple.m" -o "$tmp/ref.o"
clang -Wall -Werror -Wno-unused-function -mcpu="$cpu" -O2 -c "$host/save_sync.c" -o "$tmp/posix.o"
rustc --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort native/checks/save_location.rs \
    -Clink-arg="$tmp/ref.o" -Clink-arg="$tmp/posix.o" -lframework=Foundation -o "$tmp/check"
mkdir "$tmp/home" "$tmp/data"
env -i HOME="$tmp/home" TMPDIR="$tmp" "$tmp/check" "$tmp/data"
