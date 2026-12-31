#!/bin/sh
# Run the upstream sparse-memory tests against the Mac Rust ABI without
# including the C limiter. Use the public engine query for the bss guard.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
cat >"$work/host.rs" <<RS
#[allow(dead_code)]
#[path="$PWD/native/profile.rs"]
mod profile;
#[path="$PWD/native/fpslock.rs"]
mod fpslock;
RS
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O --crate-type staticlib "$work/host.rs" -o "$work/host.a"
{
    cat <<'C'
#define DM_GAME_PROFILE_IMPL
#include "hle.h"
int dm_fps_lock_engine(void);
void dm_fps_lock_tick(void);
static float ms_want(int fps) { return 1000.0f / fps - (fps == 60 ? 0.5f : 0); }
C
    sed -e '/^#include "..\/hle.h"/d' -e '/^#include "..\/hle_fpslock.c"/d' \
        -e 's/fb_find(); assert(!fb.n);/assert(!dm_fps_lock_engine());/' "$host/tests/t_fpslock.c"
    cat <<'C'
const dm_game_t *dm_game_cur(void) {
    static dm_game_t game = { .ue_fps_cvar="t.MaxFPS" };
    game.fps_max=test_fps_max;
    return &game;
}
C
} >"$work/limits.c"
{
    printf '%s\n' '#include "hle.h"' 'void dm_fps_lock_tick(void);'
    sed '/^#include "..\/hle_fpslock.c"/d' "$host/tests/t_resolution.c"
} >"$work/resolution.c"
for test in limits resolution; do
    "$cc" -O1 -mcpu="$cpu" -I"$host" -Wno-unused-function "$work/$test.c" "$work/host.a" -o "$work/$test"
done
env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/limits" 2>"$work/log" || { tail -14 "$work/log"; exit 1; }
for mode in unset 0 1 invalid; do
    for rate in 0 30 60; do
        for build in native old wrong asia; do
            "$work/resolution" "$mode" "$rate" "$build" >>"$work/log" 2>&1 || { tail -14 "$work/log"; exit 1; }
        done
    done
done
echo '106 timing cases, guarded bss, and 48 independent scale/interval checks passed'
