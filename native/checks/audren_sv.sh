#!/bin/sh
# Service-level audio comparisons with a synthetic, output-paced PCM device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
case ${FEO_SANITIZER:-} in
    "") flags=; set -- ;;
    address) flags="-g -fsanitize=address"; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# Export only the pinned manager. Delegate device sessions with no answer
# to the same lifecycle registration used by the Rust service dispatcher.
{
    sed -e '/^SF_SERVICE/d' -e 's/^static Result sf_audren(/Result reference(/' "$host/hle_audren_sv.c"
    cat <<'C'
uint32_t sf_session(const char *name, sf_answer answer, void *ctx, void (*close)(void *)) {
    return sf_session_lifecycle(name, answer, ctx, close, NULL, NULL);
}
C
} > "$work/reference.c"
"${CC:-clang}" -O2 -mcpu="$cpu" $flags -Wall -Werror -Wno-unused-function \
    -I"$host" -c "$work/reference.c" -o "$work/reference.o"
rustc "$@" --edition=2024 --cfg feo_host_msl -O -Dwarnings -Cpanic=abort \
    -Ctarget-cpu="$cpu" native/checks/audren_sv.rs -Clink-arg="$work/reference.o" -o "$work/check"
"$work/check" 2>"$work/log" || { tail -45 "$work/log" >&2; exit 1; }
