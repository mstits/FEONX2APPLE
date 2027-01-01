#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
runtime=${1:-"$HOME/Library/Application Support/NX2AppleRust/runtime"}
tree=$(cd "$runtime" && pwd -P)
if [ "$(native/id.sh)" != "$(cat "$tree/.feo-revision")" ]; then
    echo 'Run ./setup.sh to install the matching host before checking it.' >&2
    exit 1
fi
host="$tree/dm/host"
gfx="$tree/dm/gfx"
lib="$host/$(cat "$tree/.feo-library")"
FEO_HOST_TREE="$tree" cargo test --release --locked -p feo-install --test metal -- --ignored --nocapture
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=$(cat "$tree/.feo-cpu")
# The input stub must be the only device backend in the audio fixture.
export FEO_VK_MSL="$gfx/vk"
export FEO_SHADER_CHAIN=$(awk -F'"' '/^#define DMSH_CHAIN / {print $2}' "$gfx/nvn/dmsh_chain.h")
# A sentinel keeps the final newline through shell command substitution.
web_shim=$(sed -n '/^static NSString \*const SHIM = @R"JS(/,/^)JS";/{
    s/^static NSString \*const SHIM = @R"JS(//
    s/^)JS";$/@/
    p
}' "$host/web_apple.m")
export FEO_WEB_SHIM="${web_shim%@}"
FEO_MSL_TABLE="$host/gen/msl-macosx/host_msl_gen.rs" FEO_ARM32_BRIDGES="$host/gen/arm32_bridges_gen.rs" rustc --edition=2024 \
    --crate-type=staticlib --emit=metadata --cfg feo_host_msl -Dwarnings \
    -Cpanic=abort -Ctarget-cpu="$cpu" native/lib.rs -o "$work/production.rmeta"
rustc --edition=2024 --crate-type=staticlib -Copt-level=3 -Cpanic=abort \
    -Ctarget-cpu="$cpu" native/lib.rs -o "$work/headless.a"
# The filesystem fixtures provide their own guest callbacks and committed
# snapshot source. Link just the Rust save modules with the headless host so
# neither the full Metal host nor a second C save implementation owns them.
rustc --edition=2024 --crate-name saves --crate-type=staticlib -Dwarnings \
    -Copt-level=3 -Cpanic=abort -Ctarget-cpu="$cpu" - -o "$work/saves.a" <<RS
#[path = "$PWD/native/save_location.rs"] mod save_location;
#[path = "$PWD/native/save_sync.rs"] mod save_sync;
RS
export HOME="$work"
run() {
    testname=$1
    shift
    clang -mcpu="$cpu" -O2 -DFEO_HOST -Wno-unused-function "$@" "$lib" -Wl,-dead_strip -lobjc -framework Foundation -framework CoreFoundation -o "$work/$testname"
    "$work/$testname" >"$work/log" 2>&1 || { tail -35 "$work/log"; exit 1; }
    tail -2 "$work/log"
}
cd "$host/tests"
run motion t_motion.c
run stick t_stick_deadzone.c -fsanitize=address,undefined
run presentation t_front_present.c
run profile -DDM_GAME_PROFILE_IMPL -I.. t_game_profile.c
(
    lib="$work/headless.a"
    set -- -Dg_flag=fixture_g_flag -Dg_t0_ns=fixture_g_t0_ns -Ddm_mii_standin=fixture_mii_standin -I..
    run fs "$@" t_fs.c t_fs_stub.c "$work/saves.a"
    run fs_case "$@" t_fs_case.c "$work/saves.a"
)
(lib="$work/headless.a"; run audio -I.. t_audio.c ../hle_bigstack.c audio_input_platform_stub.c -framework AudioToolbox -framework CoreAudio -framework CoreFoundation)
cd "$gfx/tests"
run tex ../tex/tests/t_tex.c
run sparse t_sparse_layout.c
cat >"$work/chain.c" <<'C'
#include "dmsh_chain.h"
#include <string.h>
extern const char *dm_sh_chain(void);
int main(void) {
    const char *chain = dm_sh_chain();
    if (!chain || strcmp(chain, DMSH_CHAIN)) return 1;
    for (int i = 0; i < 200; ++i)
        if (dm_sh_chain() != chain) return 1;
    return 0;
}
C
run chain -I../nvn "$work/chain.c"
i=0
while [ "$i" -lt 200 ]; do
    "$host/gen/dmhost" --check-tables >"$work/tables" 2>&1
    "$work/motion" >/dev/null
    "$work/presentation" >/dev/null
    i=$((i+1))
done
tail -1 "$work/tables"
echo '200 linked host startup-table, controller fusion and presentation rounds passed'
