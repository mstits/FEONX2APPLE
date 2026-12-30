#!/bin/sh
# Feed the two real constructors and workers identical synthetic descriptors.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=engine/dm/host
# For address instrumentation use clang matching the nightly Rust toolchain.
case ${FEO_SANITIZER:-} in
    "") san=; rustflags= ;;
    address) san=-fsanitize=address; rustflags='+nightly -Zsanitizer=address -Coverflow-checks=yes' ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cat >"$work/fixture.c" <<'C'
#include <assert.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/param.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <unistd.h>
#include <stddef.h>
#include <string.h>
_Static_assert(sizeof(struct stat)==144 && offsetof(struct stat,st_mode)==4, "stat ABI");
_Static_assert(sizeof(struct rlimit)==16 && MAXPATHLEN==1024, "rlimit and path ABI");

extern int fixture_mode(int);
extern const char *fixture_path(int);
extern uint64_t fixture_limit(void);
int fixture_fstat(int fd, struct stat *st) {
    int mode = fixture_mode(fd);
    if (mode < 0) return -1;
    st->st_mode = mode;
    return 0;
}
int fixture_getrlimit(int what, struct rlimit *rl) {
    assert(what == RLIMIT_NOFILE);
    rl->rlim_cur = fixture_limit();
    return 0;
}
int fixture_fcntl(int fd, int cmd, ...) {
    assert(cmd == F_GETPATH);
    const char *p = fixture_path(fd);
    if (!p) return -1;
    va_list ap; va_start(ap, cmd);
    strcpy(va_arg(ap, char *), p);
    va_end(ap);
    return 0;
}

static void *(*start)(void *);
static void *arg;
static int detached;
int fixture_pthread_create(pthread_t *t, const pthread_attr_t *attr, void *(*f)(void *), void *x) {
    assert(!start && !attr);
    start = f; arg = x;
    if ((intptr_t)x == 11) return 1;
    *t = (pthread_t)(uintptr_t)0x1234;
    return 0;
}
int fixture_pthread_detach(pthread_t thread) {
    assert((uintptr_t)thread == 0x1234);
    ++detached;
    return 0;
}
void dm_log(const char *fmt, ...) {
    va_list ap; va_start(ap, fmt);
    vprintf(fmt, ap); putchar('\n');
    va_end(ap);
}
void run_fixture(int expected) {
    assert(!!start == !!expected && (intptr_t)arg == expected);
    assert(detached == (expected > 0 && expected != 11));
    if (expected == 7) { start(arg); abort(); }
}
C
for fn in fstat fcntl getrlimit getdtablesize pthread_create pthread_detach sleep; do
    echo "#define $fn fixture_$fn" >>"$work/rename.h"
    echo "s/^    fn $fn(/    #[link_name = \"fixture_$fn\"] fn $fn(/" >>"$work/rename.sed"
done
# Rewrite only references in the temporary source copies. The fixture
# itself and Rust's runtime retain their real libc bindings.
sed -f "$work/rename.sed" native/fdstat.rs >>"$work/fdstat.rs"
"$cc" $san -Wall -Werror -O2 -mcpu="$cpu" -c "$work/fixture.c" -o "$work/fixture.o"
"$cc" $san -Wall -Werror -O2 -mcpu="$cpu" -DDM_LOG_IMPL -include "$work/rename.h" -I"$host" \
    -c "$host/hle_fdstat.c" -o "$work/ref.o"
rustc $rustflags --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" -Ccodegen-units=1 \
    --crate-type=staticlib "$work/fdstat.rs" -o "$work/fdstat.a"
for impl in ref rust; do
    set -- -Clink-arg="$work/ref.o"
    if [ "$impl" = rust ]; then
        set -- --cfg feo_fdstat -Clink-arg=-Wl,-u,_feo_fdstat_init -Clink-arg="$work/fdstat.a"
    fi
    rustc $rustflags --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" -Clink-arg=-Wl,-dead_strip \
        native/checks/fdstat.rs -Clink-arg="$work/fixture.o" "$@" -o "$work/$impl"
    check() { env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$@"; }
    check "$work/$impl" 0
    for value in '' 0 -10 nonsense; do
        check DM_FD_LOG="$value" "$work/$impl" 0
    done
    check DM_FD_LOG=11 "$work/$impl" 11
    check DM_FD_LOG='  +7seconds' "$work/$impl" 7 >"$work/$impl.log"
    test "$(wc -l <"$work/$impl.log")" -eq 512
done
cmp "$work/ref.log" "$work/rust.log"
echo 'Descriptor logging matched 256 synthetic descriptor sets and repeat samples, opt-in and thread failure'
