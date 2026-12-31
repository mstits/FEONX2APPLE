#!/bin/sh
# Compare the real registrations against the pinned service. Both binaries
# use the same private ARM64 libopus and generated, in-memory test packets.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-codec.XXXXXXXX")
trap 'rm -r "$work"' EXIT
host=$PWD/engine/dm/host
opus=$PWD/engine/dm/third_party/opus
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
src=$PWD/native/codec.rs
feature=
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Use clang matching Rust nightly. Match registration.h by omitting
        # ASan padding only on the dense array of function pointers.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" > "$work/codec.rs"
        src="$work/codec.rs"
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Build the vendor sources in the temporary directory with the pinned
# decoder/NEON feature set, independent of the installed host or profile.
defs=$(sed -n 's/^OPUS_DEFS=//p' "$host/Makefile")
test -n "$defs"
make -s -C "$work" -j8 -f - OPUS="$opus" CC="$cc" FLAGS="$san $defs -O2 -mcpu=$cpu" <<'MAKE'
sources := $(shell find "$(OPUS)" -name '*.c')
objects := $(patsubst $(OPUS)/%.c,obj/%.o,$(sources))
libopus.a: $(objects)
	ar rcs $@ $^
obj/%.o: $(OPUS)/%.c
	mkdir -p $(@D)
	"$(CC)" $(FLAGS) -fvisibility=hidden -I"$(OPUS)" -I"$(OPUS)/include" \
	    -I"$(OPUS)/celt" -I"$(OPUS)/silk" -I"$(OPUS)/src" -c "$<" -o "$@"
MAKE
for unit in hle_codec hle_bigstack; do
    "$cc" -O2 -mcpu="$cpu" $san -Wall -Werror -I"$host" -I"$opus/include" \
        -c "$host/$unit.c" -o "$work/$unit.o"
done
export FEO_CODEC_NAMES=$work/names
awk -F '"' '/^HLE_FORCE\(/ { name=$2 }
    match($0,/h_codec_HwOpus[A-Za-z0-9_]+,/) { print substr($0,RSTART+14,RLENGTH-15), name }
' "$host/hle_codec.c" > "$FEO_CODEC_NAMES"
test "$(wc -l < "$FEO_CODEC_NAMES")" -eq 58

rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/codec.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$src"] mod codec;
RS
for side in reference rust; do
    obj=$work/hle_codec.o
    if [ "$side" = rust ]; then
        obj=$work/codec.a
        set -- "$@" -Clink-arg=-Wl,-u,_feo_codec_services
    fi
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
        native/checks/codec.rs -Clink-arg="$work/hle_bigstack.o" -Clink-arg="$obj" \
        -Clink-arg="$work/libopus.a" -Clink-arg=-Wl,-dead_strip -o "$work/$side"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" >"$work/$side.out" 2>"$work/$side.log" || {
        tail -20 "$work/$side.log" >&2; exit 1;
    }
done
cmp "$work/reference.out" "$work/rust.out"
cmp "$work/reference.log" "$work/rust.log"
echo 'Opus matched 58 registrations and 256 ordinary plus 256 guarded single, multi-stream and manager trials'

# Run the upstream Opus assertions against the Rust table. Derive C call
# signatures from HLE_FORCE, and catch fatal kind checks in child processes
# so the C fixture never attempts to longjmp through a Rust stack frame.
{
    cat <<'C'
#include "hle.h"
#include <assert.h>
#include <signal.h>
#include <sys/wait.h>
extern const hle_force_ent feo_codec_services[58];
static void *lookup(const char *name) {
    for (unsigned i = 0; i < 58; ++i)
        if (!strcmp(name, feo_codec_services[i].name)) return feo_codec_services[i].fn;
    abort();
}
static void aborted(int signum) { _exit(signum == SIGABRT ? 71 : 72); }
C
    sed -n '/^enum {$/,/^};$/p' "$host/hle_codec.c"
    awk '/^HLE_FORCE\(/ {
        decl=$0
        while (decl !~ /\) *\{/) { if (getline <= 0) exit 1; decl=decl " " $0 }
        split(decl,fields,"\"")
        sub(/^HLE_FORCE\("[^"]+", *"[^"]+", */, "", decl)
        sub(/\) *\{.*/, "", decl)
        split(decl, parts, /, */)
        sub(/^[^,]+, *[^,]+, */, "", decl)
        printf "#define %s ((%s (*)(%s))lookup(\"%s\"))\n", parts[2], parts[1], decl, fields[2]
    }' "$host/hle_codec.c"
    sed -n '/^static struct .*g_om\[16\]/,$p' "$host/tests/t_codec_opus.c" |
        sed '/^    g_died = 0;/,/^    return g_died;/c\
    pid_t pid = fork(); assert(pid >= 0);\
    if (!pid) {\
        signal(SIGABRT, aborted);\
        (void)fn(hw, \&c, \&smp, out, sizeof out, in, sizeof in);\
        _exit(0);\
    }\
    int status; assert(waitpid(pid, \&status, 0) == pid);\
    return WIFEXITED(status) \&\& WEXITSTATUS(status) == 71;
'
} > "$work/upstream.c"
set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
    set -- -fsanitize=address -fno-sanitize-link-runtime \
        "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
fi
"$cc" -O1 -mcpu="$cpu" -Wall -Werror -I"$host" "$work/upstream.c" "$work/codec.a" \
    "$work/libopus.a" -Wl,-dead_strip,-u,_feo_codec_services "$@" -o "$work/upstream"
env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/upstream" >"$work/upstream.log" 2>&1 || {
    tail -20 "$work/upstream.log" >&2; exit 1;
}
tail -1 "$work/upstream.log"
