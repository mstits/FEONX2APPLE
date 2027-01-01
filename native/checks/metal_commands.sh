#!/bin/sh
# Differential CPU replay with the driver's actual cursor and scan loops.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_commands.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

# Stop prefetch before loading a library. The conversion scans submit
# candidates to fixture receivers instead of creating a compute encoder.
extract() {
    awk '
        /^static const uint8_t \*g_exec_next;/ { emit = 1 }
        /^static void draw\(const p_draw \*dw, const p_draw_idx \*di\);/ { emit = 0 }
        /^static void shader_prefetch_rest\(void\) \{/ { prefetch = 1 }
        prefetch && /^    op_cursor cur =/ {
            print "static void programs(void) {"
            emit = 1
        }
        prefetch && /^        const p_bind_program \*bp_ = aq;/ {
            print "        receive_program(aq);\n    }\n}"
            prefetch = emit = 0
        }
        /^#define (IXC|WIDE)_MAX / { print }
        /^static void (ixc|wide)_run\(/ { scan = $3; sub(/\(.*/, "", scan) }
        scan && /^    if \(g_exec_next && g_ret_n <= 8\)/ {
            print "static void " scan "(void) {"
            emit = 1
        }
        scan && emit && /^    }$/ {
            print "    }\n}"
            scan = emit = 0
        }
        /^enum \{ CSH_BAR =/ { print }
        /^static int csh_dispatch_ahead\(void\) \{/ { emit = 1 }
        /^static int cs_hoist_try\(NvProg \*pr0,.*\{$/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/commands.h"
}
compile() {
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror \
        -I"$work" -I"$nvn" -I"$nvn/include" -c native/checks/metal_commands.c "$@"
}
check() {
    san=$1
    shift
    extract "$nvn"
    compile $san -DFEO_REFERENCE -o "$work/reference.o"
    extract "$stage"
    grep -q 'extern feo_command feo_op_next' "$work/commands.h"
    compile $san -o "$work/fixture.o"
    if [ -n "$san" ]; then
        rustc --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
            --crate-type=staticlib native/metal_commands.rs -o "$work/commands.a"
        "${CC:-clang}" $san "$work/reference.o" "$work/fixture.o" "$work/commands.a" -o "$work/check"
    else
        rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/reference.o" -Clink-arg="$work/fixture.o" - -o "$work/check" <<RS
#![no_main]
#[path="$PWD/native/metal_commands.rs"] mod metal_commands;
RS
    fi
    "$work/check"
}
case ${FEO_SANITIZER:-} in
    "")
        check ""
        if [ "${FEO_BENCH:-0}" = 1 ]; then "$work/check" bench; fi
        ;;
    address)
        # Apple Clang and rustc use different ASan runtimes.
        check -fsanitize=address
        check "" +nightly -Zsanitizer=address -Coverflow-checks=yes
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
