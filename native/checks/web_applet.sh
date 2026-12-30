#!/bin/sh
# Mock the front end in both binaries. No WebKit, browser, page scripts or network.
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
    address)
        # Use clang matching Rust nightly. As in registration.h, only the
        # section's contiguous table must be free of ASan global redzones.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -I"$host" \
    -c "$host/hle_bigstack.c" -o "$work/big.o"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -I"$host" -DDM_TEST_WEB_FRONT \
    -c "$host/hle_web.c" -o "$work/web.o"
{
    if [ -n "$san" ]; then
        echo '#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' native/web_applet.rs > "$work/web_applet.rs"
        printf '#[path = "%s/web_applet.rs"] mod web_applet;\n' "$work"
    else
        echo '#[path = "native/web_applet.rs"] mod web_applet;'
    fi
    echo '#[path = "native/force.rs"] mod force;'
} | rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/web.a"

# Use the pinned declaration names as lookup keys. Orders in __DATA,swforce
# need not match, but the registered symbols and descriptions must.
export FEO_WEB_NAMES="$work/names"
awk '/^HLE_FORCE/ {split($0, a, "\""); name=a[2]}
     match($0,/h_webs?_[A-Za-z0-9_]+,/) {
         print substr($0,RSTART,RLENGTH-1), name
     }' "$host/hle_web.c" > "$FEO_WEB_NAMES"
test "$(wc -l < "$FEO_WEB_NAMES")" -eq 14
for side in reference rust; do
    input=$work/web.o
    if [ "$side" = rust ]; then
        input=$work/web.a
        set -- "$@" -Clink-arg=-Wl,-u,_feo_web_services
    fi
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/web_applet.rs -Clink-arg="$work/big.o" \
        -Clink-arg=-Wl,-dead_strip -Clink-arg="$input" -o "$work/$side"
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i HOME="$PWD" TMPDIR="$PWD" "$work/$side") \
        > "$work/$side.out" 2>"$work/$side.log" || { tail -25 "$work/$side.log"; exit 1; }
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Offline web applet matched 14 registrations, 256 ordinary and 256 guarded sessions, queue overflow, callbacks and teardown'

(cd "$work/rust-home" && env -i HOME="$PWD" TMPDIR="$PWD" "$work/rust" --contention) \
    >"$work/stress.log" 2>&1 || { tail -25 "$work/stress.log"; exit 1; }
echo 'Web sessions passed 400 simultaneous Start trials with balanced scheduler waits'

# Adapt upstream's private state checks to NeedsWaitForExit and the actual
# bound event. Use a worker callback for the injected wait failure because
# Rust does not use the fixture's C pthread_cond_wait macro.
{
    cat <<'C'
#include "hle.h"
#include "front.h"
#include "dm_input.h"
#include <pthread.h>
#include <assert.h>
enum { ARG_SIZE = 0x2000, TLV_DOCUMENT_PATH = 6, TLV_BOOT_MODE = 0x41, BOOT_INITIALLY_HIDDEN = 1 };
static void *g_ev_web;
extern const hle_force_ent feo_web_services[14];
static hle_force_ent hook(const char *name) {
    for (unsigned i = 0; i < 14; i++)
        if (!strcmp(feo_web_services[i].name, name)) return feo_web_services[i];
    abort();
}
#include <stdatomic.h>
static atomic_int waiting;
int dm_teardown_is_parking(void) { atomic_store(&waiting, 1); return 0; }
void dm_teardown_check_current_thread(void) { abort(); }
void dm_thread_native_wait(int entering) { (void)entering; abort(); }
C
    awk '{printf "#define hle_force_%s hook(\"%s\")\n", $1, $2}' "$FEO_WEB_NAMES"
    cat <<'C'
#define h_webs_Start   ((Result (*)(void *, void **, const uint8_t *))hle_force_h_webs_Start.fn)
#define h_webs_Appear  ((unsigned (*)(void *))hle_force_h_webs_Appear.fn)
#define h_webs_ReqExit ((void (*)(void *))hle_force_h_webs_ReqExit.fn)
#define h_webs_Recv    ((unsigned (*)(void *, size_t *, char *, size_t))hle_force_h_webs_Recv.fn)
#define h_webs_Wait    ((Result (*)(void *, void *))hle_force_h_webs_Wait.fn)
#define h_web_Offline  ((Result (*)(void *, const uint8_t *))hle_force_h_web_Offline.fn)
#define g_web_state    (((unsigned (*)(const void *))hle_force_h_webs_Needs.fn)(NULL))
C
    testsrc="$host/tests/t_web_stack.c"
    sed -n '/^#include <assert.h>/,/^static int fail_waited;/{ /^static int fail_waited;/d; p; }' "$testsrc" |
        sed 's/{ assert(g == g_ev_web \&\& !autoclear);/{ if (!g_ev_web) g_ev_web = g; assert(g == g_ev_web \&\& !autoclear);/;s|/tmp/nxnative-web-stack-|nxnative-web-stack-|'
    cat <<'C'
static void *fail_page(void *unused) {
    (void)unused;
    while (!atomic_load(&waiting)) usleep(1000);
    dm_web_failed("synthetic load error");
    return NULL;
}
C
    sed -n '/^static void start_page/,$p' "$testsrc" |
        sed 's/fail_waited = 1;/pthread_t failure; atomic_store(\&waiting, 0); assert(!pthread_create(\&failure, NULL, fail_page, NULL));/
s/!fail_waited);/!pthread_join(failure, NULL));/'
} > "$work/upstream.c"
"$cc" -mcpu="$cpu" -O1 $san -Wall -Werror -Wno-unused-function -I"$host" \
    "$work/upstream.c" "$work/big.o" "$work/web.a" -o "$work/upstream"
(cd "$work" && env -i HOME="$PWD" TMPDIR="$PWD" ./upstream) >"$work/upstream.log" 2>&1 || {
    tail -25 "$work/upstream.log"; exit 1;
}
tail -1 "$work/upstream.log"
