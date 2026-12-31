#!/bin/sh
# Only the fixture queue runs. Disable Mach policy promotion on test threads.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/audren.XXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
set --
case ${FEO_SANITIZER:-} in
    "") flags= ;;
    address) flags=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"${CC:-clang}" -mcpu="$cpu" -O2 $flags -Wall -Werror -Wno-unused-function \
    -Iengine/dm/host -c native/checks/audren.c -o "$work/fixture.o"
{
    if [ -n "$flags" ]; then
        echo '#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' native/audren.rs > "$work/audren.rs"
        printf '#[path = "%s/audren.rs"] mod audren;\n' "$work"
    else
        echo '#[path = "native/audren.rs"] mod audren;'
    fi
    cat <<'RS'
#[path = "native/audio.rs"] mod audio;
#[path = "native/force.rs"] mod force;
#[path = "native/bigstack.rs"] mod bigstack;
unsafe extern "C" { fn compare(layout: i32) -> i32; }
fn main() {
    let sdk = std::env::args().nth(1).unwrap().parse().unwrap();
    assert_eq!(unsafe { compare(sdk) }, 0);
}
RS
} | rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    - -Clink-arg="$work/fixture.o" -Clink-arg=-Wl,-u,_feo_audren_services -o "$work/check"
for sdk in 4 5 6 8 16 20 21; do
    DM_AUDREN_RT=0 "$work/check" "$sdk" 2>"$work/log" || { tail -35 "$work/log" >&2; exit 1; }
done
echo 'audren matched 25 registrations, 4096 work budgets, 1680 paired sessions and 1680 output blocks across seven SDK layouts'
