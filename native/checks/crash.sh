#!/bin/sh
# The fixture invokes captured handlers with synthetic Darwin contexts.
# Neither implementation installs signals, reads process memory or samples.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-crash.XXXXXX")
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

cat >"$work/reference.c" <<'C'
#include <stdlib.h>
#include <signal.h>
#include <sys/ucontext.h>
#include <unistd.h>
#include <sys/wait.h>
#include <dlfcn.h>
#include <spawn.h>
#include <mach/mach.h>
unsigned fixture_alarm(unsigned);
int fixture_sigaction(int, const struct sigaction *, struct sigaction *);
int fixture_sigaltstack(const stack_t *, stack_t *);
int fixture_vm_read(unsigned, uintptr_t, size_t, uintptr_t, size_t *);
int fixture_dladdr(const void *, Dl_info *);
int fixture_spawn(pid_t *, const char *, const posix_spawn_file_actions_t *, const posix_spawnattr_t *, char *const[], char *const[]);
pid_t fixture_waitpid(pid_t, int *, int);
#define alarm fixture_alarm
#define sigaction(...) fixture_sigaction(__VA_ARGS__)
#define sigaltstack(...) fixture_sigaltstack(__VA_ARGS__)
#define vm_read_overwrite fixture_vm_read
#define dladdr fixture_dladdr
#define posix_spawn fixture_spawn
#define waitpid fixture_waitpid
#pragma GCC poison system
#include "crash.c"
int test_sample(const char *path) { return watch_sample(path); }
uint64_t test_parse(const char *value) { return stall_log_parse(value); }
int test_stall(int reset, uint64_t frame, uint64_t last, uint64_t t, uint64_t threshold, int active, uint64_t *elapsed) {
    static stall_log_state st;
    if (reset) st = (stall_log_state){0};
    return stall_log_check(&st, frame, last, t, threshold, active, elapsed);
}
C
compile() {
    "$cc" -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -I"$host" \
        -DDM_GAME_PROFILE_IMPL -DDM_ARM32_IMPL "$@"
}
compile $san native/checks/crash.c "$work/reference.c" -o "$work/reference"
# Link the Rust ASan runtime independently of Apple Clang's runtime.
compile -c native/checks/crash.c -o "$work/fixture.o"
{
    echo '#![no_main]'
    cat native/crash.rs native/checks/crash.rs
} >"$work/trials.rs"
rustc "$@" --cfg test --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    "$work/trials.rs" -Clink-arg="$work/fixture.o" -o "$work/port"

cd "$work"
run() {
    which=$1
    shift
    code=0
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "./$which" "$@" >"$which.out" 2>&1 || code=$?
    test "$code" = "$expected"
}
compare() {
    expected=$1
    shift
    run reference "$@"
    run port "$@"
    diff -u reference.out port.out
}
compare 0
grep -qx 'completed 256 rounds' port.out
for sig in 4 5 6 10 11 14; do
    compare $((128 + sig)) "$sig"
    grep -q '^\[dm\] CRASH sig=' port.out
    grep -q '^census$' port.out
done
compare 134 11 recursive
grep -q '^census$' port.out
compare 139 11 held
grep -q 'stderr held for 1 s' port.out
echo 'Crash diagnostics matched 256 simulated sessions, watchdog decisions, synthetic stack reads, six fatal signals and locked stderr.'
