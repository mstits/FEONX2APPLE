#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -r "$tmp"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
# Give the pinned helpers external linkage, and supply private synthetic
# frequency tables in place of the reference's IOKit registry lookups.
sed 's/^static //; s/; static int g_nfreq/; int g_nfreq/' "$host/sysprof.m" > "$tmp/reference.m"
set --
for fn in IOServiceNameMatching IOServiceGetMatchingServices IOIteratorNext IOObjectRelease \
          IORegistryEntryCreateCFProperty IORegistryEntryCreateCFProperties dm_sysprof_start; do
    set -- "$@" "-D$fn=ref_$fn"
done
clang -O2 -mcpu="$cpu" -I"$host" -Wall -Werror -fobjc-arc "$@" -c "$tmp/reference.m" -o "$tmp/ref.o"
rustc --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort native/checks/sysprof.rs \
    -Clink-arg="$tmp/ref.o" -lframework=Foundation -o "$tmp/check"
env -i HOME="$tmp" TMPDIR="$tmp" "$tmp/check" "$tmp" \
    2>"$tmp/log" || { tail -15 "$tmp/log"; exit 1; }
env -i HOME="$tmp" TMPDIR="$tmp" DM_SYSPROF="$tmp/sample.tsv" "$tmp/check" --sample
