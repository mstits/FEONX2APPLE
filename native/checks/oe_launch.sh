#!/bin/sh
# Exercise launch planning only. No guest, process replacement or real save
# files are involved. The pinned test supplies front-end and save stubs.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -O2 -Wall -Werror -Wno-unused-function -mcpu="$cpu" $san -I"$host" \
    -include dm.h -xc -c - -o "$work/ref.o" <<'C'
#define main upstream_main
#define dm_oe_execute upstream_oe_execute
#include "tests/t_oe.c"
#undef dm_oe_execute
#undef main
void dm_touch_mode_change(void) {}
static prog_plan original;
void controls(int fs,int retired,unsigned users) {
    fs_handoff=fs;
    choice_used=retired;
    pushed_users=users;
}
int base_plan(int index,const void *input, size_t n,int relaunch) {
    return oe_plan(index,input,n,relaunch,&original,"test");
}
const char *base_exe(void) {return original.exe;}
const char *base_cwd(void) {return original.cwd;}
char **base_args(void) {return original.argv;}
char **base_vars(void) {return original.env;}
unsigned long long base_id(void) {return DM_GAME_PROGRAM_ID;}
C

# Test private plan state without exposing a bridge in the production host.
sed -n '/^mod launch {$/,/^}$/p' native/oe.rs | sed '1d;$d' > "$work/plan.rs"
grep -q 'fn plan(' "$work/plan.rs"
FEO_OE_PLAN="$work/plan.rs" rustc "$@" --edition 2024 -Dwarnings -O -Cpanic=abort \
    -Ctarget-cpu="$cpu" native/checks/oe_launch.rs -Clink-arg="$work/ref.o" \
    -Clink-arg=-Wl,-dead_strip -o "$work/check"
cd "$work"
env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/check" \
    2>"$work/diagnostics" || { tail -16 "$work/diagnostics"; exit 1; }
