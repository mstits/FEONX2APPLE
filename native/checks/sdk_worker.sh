#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-workers.XXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
# The Rust nightly sanitizer needs matching Clang instrumentation (LLVM 22).
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Catch intentional fatal paths in child processes without writing crash reports.
"$cc" $san -mcpu="$cpu" -O2 -I"$host" -Wall -Werror -x c -c - -o "$work/ref.o" <<'C'
#define DM_ARM32_IMPL
#define dm_guest_thread_spawn reference_spawn
#define dm_guest_thread_join reference_join
#include "hle_guestthread.c"
#include <signal.h>
static void expected(int sig) { _exit(sig == SIGABRT ? 86 : 87); }
void expect_abort(void) { signal(SIGABRT, expected); }
C
rustc "$@" --edition=2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    native/checks/sdk_worker.rs -Clink-arg="$work/ref.o" -o "$work/check"
run() {
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$1" >"$work/log" 2>&1 || { tail -30 "$work/log"; exit 1; }
    tail -1 "$work/log"
}
run "$work/check"

# Upstream memory tests use large fixed guest ranges. Keep them outside
# ASan's shadow mappings and use the production worker and guest TLS together.
rustc --edition=2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib --crate-name host_workers - -o "$work/workers.a" <<'RS'
#[path = "native/guest_thread.rs"] mod guest_thread;
#[path = "native/sdk_worker.rs"] mod sdk_worker;
RS
# The upstream fixture includes the old helper directly. Preserve its SDK
# allocator and assertions checking the stack survives DestroyThread copyback.
sed '/^#include "..\/hle_guestthread.c"/c\
void *dm_guest_thread_spawn(void (*)(void *), void *, int, size_t);\
void dm_guest_thread_join(void *);' "$host/tests/t_svc_memory.c" > "$work/svc.c"
set -- -mcpu="$cpu" -Wl,-dead_strip -O1 -Wall -Werror -Wno-unused-function
"$cc" "$@" -I"$host/tests/memory_profile" -I"$host/tests" -I"$host" \
    -framework CoreFoundation -fsanitize=undefined -fno-sanitize-recover=all \
    "$work/svc.c" "$work/workers.a" -o "$work/svc"
run "$work/svc"

cargo build -q --locked --release -p feo-install --bin feo-compile
compiler=$PWD/target/release/feo-compile
(cd "$host" && "$compiler" arm32 "$work/arm32_bridges_gen.h")
FEO_ARM32_BRIDGES="$work/arm32_bridges_gen.rs" rustc --edition=2024 -O -Dwarnings \
    -Cpanic=abort -Ctarget-cpu="$cpu" --crate-type=staticlib --crate-name arm_workers \
    - -o "$work/arm-workers.a" <<'RS'
#[path = "native/guest_thread.rs"] mod guest_thread;
#[path = "native/sdk_worker.rs"] mod sdk_worker;
#[path = "native/arm32.rs"] mod arm32;
RS
cat > "$work/restart.c" <<'C'
#define main memory_tests
#define svc_dispatch fixture_svc
#include "tests/t_arm32_memory.c"
#undef svc_dispatch
#undef main
// The fixture models only the first two arguments. The host dispatch ABI
// also carries an AArch64 gate address, which is absent for ARM32.
uint64_t svc_dispatch(int n, uint64_t *r, uint64_t site) {
    assert(!site);
    return fixture_svc(n, r);
}
static void report_top(void *out) { *(uint32_t *)out = arm32_thread_ctx()->r[13]; }
int main(void) {
    if (memory_tests()) return 1;
    guest_start();
    uint32_t first = 0, next = 0;
    dm_guest_thread_join(dm_guest_thread_spawn(report_top, &first, 9, 0x10000));
    arm32_teardown();
    arm32_runtime_init();
    g_is_arm32 = 1;
    // The next session has already repurposed the old stack's address.
    uint32_t data = arm32_alloc_aux(0x10000, 16);
    dm_guest_thread_join(dm_guest_thread_spawn(report_top, &next, 9, 0x10000));
    assert(first == data + 0x10000 && next == data + 0x20000);
    arm32_teardown();
    puts("ARM32 memory and worker stack reuse across sessions passed");
    return 0;
}
C
"$cc" "$@" -DDM_TEST_REAL_THREAD -DDM_TEST_GUEST_CLOCK -I"$host" -I"$work" \
    "$work/restart.c" "$host/tests/t_condvar_stub.c" \
    "$host/arm32_entry.S" "$host/hle_thread.c" "$host/hle_os.c" "$work/arm-workers.a" -o "$work/arm32"
run "$work/arm32"
