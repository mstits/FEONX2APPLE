#!/bin/sh
# Compare dispatch only. Neither side links sockets or the Apple TLS backend.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
src=$PWD/native/ssl.rs
san=
feature=
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        # Use Clang matching Rust nightly's LLVM. Preserve the packed section.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" >"$work/ssl.rs"
        src=$work/ssl.rs
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Make typed invocations from each pinned guest signature, with a separate
# pointer or scalar for each argument position. The integer overloads of
# Read, Write and Pending receive a private output pointer in the backend.
awk '
    /^HLE_FORCE\(/ {
        sub(/^HLE_FORCE\("[^"]+", *"[^"]+", */, "")
        sub(/\) *\{.*/, "")
        n = split($0, a, /, */)
        if (n < 3 || n > 8) exit 1
        printf "CHECK(%d, %s, %s", total++, a[2], (a[1] == "void" ? "DISCARD" : "VALUE")
        for (i = 3; i <= n; i++) {
            if (a[i] ~ /\*/) printf ", pointer(%d)", i-3
            else if (a[i] ~ /^(unsigned|int|uint64_t) /) printf ", scalar(%d)", i-3
            else exit 1
        }
        print ");"
    }
    END { if (total != 79) exit 1 }' "$host/hle_ssl.c" >"$work/calls.h"

# Record the exact backend symbol and arguments, including property selectors,
# capacities and boolean flags. Provide synthetic counts for the I/O overloads.
awk '
    /^uint32_t dm_ssl_/ && !/dm_ssl_finalize\(/ {
        sub(/;$/, "")
        print $0 " {"
        sub(/^[^(]*\(/, "")
        sub(/\)$/, "")
        n = split($0, a, /, */)
        if (n < 1 || n > 6) exit 1
        printf "    return record(__func__, (const uintptr_t[6]){"
        for (i = 1; i <= n; i++) {
            count = a[i] ~ /^int \*out$/
            sub(/^.*[ *]/, "", a[i])
            printf "%s%s(%s)", (i > 1 ? ", " : ""), (count ? "io_count" : "(uintptr_t)"), a[i]
        }
        print "});\n}"
        total++
    }
    END { if (total != 30) exit 1 }' "$host/ssl_backend.h" >"$work/record.h"

for src_c in "$host/hle_bigstack.c" native/checks/ssl.c; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" -I"$work" \
        -c "$src_c" -o "$work/$(basename "$src_c").o"
done
rustc "$@" --edition 2024 -Dwarnings -Ctarget-cpu="$cpu" -O -Cpanic=abort - \
    -Clink-arg="$work/hle_bigstack.c.o" -Clink-arg="$work/ssl.c.o" \
    -Clink-arg=-Wl,-u,_feo_ssl_services -o "$work/check" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$src"] mod ssl;
unsafe extern "C" { fn compare_dispatch(); }
fn main() { unsafe { compare_dispatch() }; }
RS
"$work/check"
