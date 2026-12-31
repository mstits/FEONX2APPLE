#!/bin/sh
# Compare executable startup in fresh processes. The mock front end calls
# the guest entry on synthetic symbols only, in both SDK ABIs.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-host-entry.XXXXXX")
trap 'rm -r "$work"' EXIT
host=engine/dm/host
cc=${CC:-clang}
cpu=${FEO_CPU:-native}
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cat >"$work/test.rs" <<RS
#![no_main]
#[allow(dead_code)]
#[path="$PWD/native/profile.rs"] mod profile;
#[path="$PWD/native/host_entry.rs"] mod host_entry;
RS
cat >"$work/reference.c" <<'C'
#define main pinned_main
#include "main.c"
#undef main
void feo_fdstat_init(void);
int feo_host_main(int argc, char **argv) {
    feo_fdstat_init();
    return pinned_main(argc, argv);
}
C
compile() {
    "$cc" -I"$host" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function $san \
        -DDM_GAME_PROFILE_IMPL -DDM_LOG_IMPL -DDM_ARM32_IMPL "$@"
}
compile -c native/checks/host_entry.c -o "$work/fixture.o"
compile -c "$work/reference.c" -o "$work/reference.o"
compile "$work/fixture.o" "$work/reference.o" -Wl,-e,_feo_host_main -Wl,-dead_strip \
    -framework CoreFoundation -o "$work/reference"
if [ -n "$san" ]; then
    # Apple Clang and nightly Rust use distinct ASan runtime versions.
    # Link the Rust probe with rustc and an uninstrumented callback object.
    san=
    compile -c native/checks/host_entry.c -o "$work/fixture.o"
    rustc +nightly -Zsanitizer=address --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort \
        -Ccodegen-units=1 -O -Dwarnings "$work/test.rs" -Clink-arg="$work/fixture.o" \
        -Clink-arg=-Wl,-e,_feo_host_main -o "$work/port"
else
    rustc --edition 2024 --crate-type staticlib -Ctarget-cpu="$cpu" -Cpanic=abort \
        -Ccodegen-units=1 -O -Dwarnings "$work/test.rs" -o "$work/port.a"
    compile "$work/fixture.o" "$work/port.a" -Wl,-e,_feo_host_main -Wl,-dead_strip \
        -framework CoreFoundation -o "$work/port"
fi
cd "$work"
mkdir modules
run() {
    side=$1
    shift
    rc=0
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" ROUND="$round" ${opts:-} "./$side" "$@" >"$side.out" || rc=$?
    echo "exit $rc" >> "$side.out"
}
compare() {
    run reference "$@"
    run port "$@"
    diff -u reference.out port.out
    grep -qx "exit ${want:-0}" port.out
}
round=0
while [ "$round" -lt 512 ]; do
    case $(((round / 2) % 7)) in
        0) id=alpha ;;
        1) id=beta ;;
        2) id=0123456789abcdef0123456789abcdef987 ;;
        3) id=none ;;
        4) id=unlisted ;;
        5) id='' ;;
        6) id='alpha trailing' ;;
    esac
    printf 'comment %s\n# BUILD_ID\t%s\n# BUILD_ID beta\n' "$round" "$id" >modules/main.fixups.tsv
    case $(((round / 2) % 5)) in
        0) set -- modules one/two sdk ;;
        1) set -- modules -- ;;
        *) set -- modules ;;
    esac
    # Explicit argv from C's early-start copy dangles after it joins.
    # Compare explicit arguments synchronously, then separately verify
    # the Rust early-start path keeps them alive through guest startup.
    if [ "$round" -lt 256 ] && [ $((round % 3)) -eq 1 ]; then
        set -- modules -- "round $round" '' --
        n=$((round % 71))
        while [ "$n" -gt 0 ]; do set -- "$@" "word$n"; n=$((n-1)); done
    fi
    compare "$@"
    grep -qx done port.out
    round=$((round+1))
done
for round in 512 513; do
    opts=DM_PRELOAD=1
    run port modules -- 'retained after preload' ''
    grep -Fqx ' [game] [retained after preload] []' port.out
    grep -qx 'exit 0' port.out
done
opts=
round=514
want=1 compare --check-tables
opts="DM_PSO_PREBUILD=tool PSO=1"
want=0 compare
opts="DM_PSO_PREBUILD=tool PSO=2"
want=1 compare
opts=
want=91 compare
round=600
want=91 compare modules
round=601
want=91 compare modules
echo 'Host entry matched 512 synthetic ARM32 and AArch64 launches, table, prebuild and fatal paths. Preloaded guest arguments survived the join.'
