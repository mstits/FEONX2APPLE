#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -r "$tmp"' EXIT
host=engine/dm/host
cpu=${FEO_CPU:-native}
set --
for fn in default_fill init load_file is_loaded_from_file set_override teardown by_program \
          app_title_id program_count cur; do
    set -- "$@" "-Ddm_game_$fn=ref_dm_game_$fn"
done
clang -Wall -Werror -mcpu="$cpu" -O2 -I"$host" "$@" -c "$host/game_profile.c" -o "$tmp/ref.o"
rustc --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort native/checks/game_profile.rs \
    -Clink-arg="$tmp/ref.o" -o "$tmp/check"
env -i HOME="$tmp" TMPDIR="$tmp" DM_PROGRAM=' +2preview' "$tmp/check" "$tmp" \
    2>"$tmp/log" || { tail -20 "$tmp/log"; exit 1; }
