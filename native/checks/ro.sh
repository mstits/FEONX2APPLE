#!/bin/sh
# All image data is synthetic. Captures stay in the per-run scratch directory.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    -c native/checks/ro.c -o "$work/fixture.o"
{
    if [ -n "$san" ]; then
        echo '#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' native/ro.rs > "$work/ro.rs"
        printf '#[path = "%s/ro.rs"] mod ro;\n' "$work"
    else
        echo '#[path = "native/ro.rs"] mod ro;'
    fi
    cat <<'RS'
#[path = "native/force.rs"] mod force;
#[path = "native/bigstack.rs"] mod bigstack;
unsafe extern "C" { fn ro_compare() -> i32; }
fn main() { assert_eq!(unsafe { ro_compare() }, 0); }
RS
} | rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    - -Clink-arg="$work/fixture.o" -Clink-arg=-Wl,-u,_feo_ro_services,-u,_feo_eos_services -o "$work/check"
(
    cd "$work"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" ./check || {
        tail -12 ./*.log >&2
        exit 1
    }
    cmp ref.log rust.log
)
echo 'RO matched 14 registrations and 512 synthetic module trials, including stack switches, callbacks, diagnostics and capture'
