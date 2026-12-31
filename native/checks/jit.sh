#!/bin/sh
# All plugin functions are local mocks. No generated code can run.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/jit.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
san=
feature=
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]'
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -Iengine/dm/host \
    -c native/checks/jit.c -o "$work/fixture.o"
# Redirect only the module under test. The allocator, stderr stack shim
# and test runtime keep their own ordinary system calls.
awk -v sanitize="$san" '
    /fn (mmap|munmap|mprotect|arc4random_buf|pthread_jit_write_protect_np|sys_icache_invalidate)\(/ {
        split($2, parts, "(")
        printf "#[link_name = \"mock_%s\"]\n", parts[1]
        ++count
    }
    sanitize && /^#\[unsafe\(link_section/ { print "#[sanitize(address = \"off\")]" }
    { print }
    END { if (count != 6) exit 1 }
' native/jit.rs >"$work/jit.rs"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings - \
    -Clink-arg="$work/fixture.o" -Clink-arg=-Wl,-u,_feo_jit_services -o "$work/check" <<RS
$feature
#[path = "native/force.rs"] mod force;
#[path = "native/bigstack.rs"] mod bigstack;
#[path = "$work/jit.rs"] mod jit;
unsafe extern "C" { fn jit_compare() -> i32; }
fn main() { assert_eq!(unsafe { jit_compare() }, 0); }
RS
(
    cd "$work"
    mkdir ref rust
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_JIT_CAPTURE=. DM_JIT_MISS_DUMP=. \
        ./check || { tail -15 ./*.log >&2; exit 1; }
    cmp ref.log rust.log
    diff -qr ref rust
)
echo 'JIT matched 7 registrations, 320 mocked plugin calls, 256 image trials and 16 abort paths'
