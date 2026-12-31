#!/bin/sh
# Identical synthetic pthreads, register snapshots, events and clock traces
# against the pinned C scheduler and the Apple silicon Rust implementation.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-thread.XXXXXX")
trap 'rm -r "$work"' EXIT
host=engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -I"$host" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function "$@"
}
compile $san -Dnanosleep=fixture_sleep -c "$host/hle_thread.c" -o "$work/ref.o"
compile $san native/checks/thread.c "$work/ref.o" -o "$work/reference"
compile -c native/checks/thread.c -o "$work/test.o"
# Keep Darwin's nanosleep unchanged in the fixture and libc.
sed '/fn nanosleep(/i\
    #[link_name = "fixture_sleep"]
/fn pthread_override_qos_class_start_np(/i\
    #[link_name = "fixture_override_start"]
/fn pthread_override_qos_class_end_np(/i\
    #[link_name = "fixture_override_end"]
' native/thread.rs >"$work/thread.rs"
cp native/thread_diag.rs native/thread_yield.rs "$work"
cat >"$work/test.rs" <<RS
#![no_main]
#[allow(dead_code)]
#[path="$PWD/native/profile.rs"] mod profile;
#[allow(dead_code)]
#[path="$PWD/native/service.rs"] mod service;
mod thread;
RS
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 -O -Dwarnings \
    "$work/test.rs" -Clink-arg="$work/test.o" -o "$work/port"
cd "$work"
for mode in 0 1; do
    for side in reference port; do
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_QOS_MAP="$mode" \
            "./$side" >"$side.out" 2>"$side.err" || { tail -20 "$side.err"; exit 1; }
    done
    diff -u reference.out port.out
    cat port.out
    # Extra regression. The pinned C early return on parking retains G,
    # so it cannot serve as an oracle for this shutdown-only case.
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_PREEMPT="$mode" \
        ./port handoff 2>handoff.err || { tail -20 handoff.err; exit 1; }
done
env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_QOS_MAP=1 \
    ./port override 2>override.err || { tail -20 override.err; exit 1; }
