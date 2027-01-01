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
    -Ddm_audren_work_size=ref_size -Ddm_audio_device_changed=ref_output \
    -Ddm_audio_input_device_changed=ref_input -Ddm_audren_pause=ref_pause \
    -Ddm_audren_stop_all=ref_stop -Ddm_audren_teardown_post=ref_teardown \
    -Iengine/dm/host -c engine/dm/host/hle_audren.c -o "$work/reference.o"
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
#[path = "native/checks/audren.rs"] mod fixture;
fn main() { fixture::main() }
RS
} | rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    - -Clink-arg="$work/reference.o" -Clink-arg=-Wl,-u,_feo_audren_services -o "$work/check"
nm -u "$work/check" >"$work/imports"
if grep -E '_(AudioObject|AudioUnit|AudioOutputUnit|AudioComponent|AudioFormat|dm_audio_input_|dm_pcmout_)' "$work/imports"; then
    echo 'Unexpected audio import' >&2
    exit 1
fi
for sdk in 4 5 6 8 16 20 21; do
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_AUDREN_RT=0 "$work/check" "$sdk" 2>"$work/log" || { tail -35 "$work/log" >&2; exit 1; }
done
echo 'audren matched 25 registrations, 4096 work budgets, 1680 paired sessions and 1680 output blocks across seven SDK layouts'
