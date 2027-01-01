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
    address)
        # Set CC to the Clang matching nightly Rust (for example, llvm@22).
        san=-fsanitize=address
        rt=$("$cc" --print-resource-dir)/lib/darwin
        set -- +nightly -Zsanitizer=address -Zexternal-clangrt -Clinker="$cc" \
            -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -I"$host" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function "$@"
}
build() {
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 -O -Dwarnings
}
# Check the scheduler's Darwin ABI assumptions against the active SDK.
# dm.h also supplies the engine's weak defaults when linking the Rust port.
sdk_headers() {
    compile -x c -include "$host/dm.h" -include mach/mach.h -include pthread/qos.h \
        -include signal.h -include sys/ucontext.h -include time.h "$@" /dev/null
}
sdk_headers -Xclang -fdump-record-layouts-complete -c -o "$work/dm.o" >"$work/layout"
sdk_headers -E -P -dD >"$work/headers"
rustc --edition 2024 -Dwarnings native/checks/thread_abi.rs -o "$work/abi"
"$work/abi" "$work/layout" "$work/headers"
compile $san -Dnanosleep=fixture_sleep -c "$host/hle_thread.c" -o "$work/ref.o"
build "$@" native/checks/thread.rs -Clink-arg="$work/ref.o" -o "$work/reference"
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
#[allow(dead_code)]
#[path="$PWD/native/profile.rs"] mod profile;
#[allow(dead_code)]
#[path="$PWD/native/service.rs"] mod service;
mod thread;
RS
build "$@" --crate-type=lib --crate-name thread_scheduler --emit=obj "$work/test.rs" -o "$work/impl.o"
build "$@" native/checks/thread.rs -Clink-arg="$work/impl.o" -Clink-arg="$work/dm.o" -o "$work/port"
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
