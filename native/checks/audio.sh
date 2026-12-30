#!/bin/sh
# Exercise the hardware-free host suites and benchmark the Rust audio kernels.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mode=${1:-audio}
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-"$PWD/target/release/feo-install"}
host="$work/dm/host"
tests="$host/tests"
mkdir "$work/dm"
rsync -a --exclude=gen --exclude=build --exclude=dmhost --exclude='*.dSYM' \
    engine/dm/host engine/dm/sanitizers "$work/dm/"
for name in $(env | sed -n 's/^\(DM_[a-zA-Z_0-9]*\)=.*/\1/p'); do
    unset "$name"
done

# Sanitizer checks need nightly Rust and a matching LLVM clang on PATH.
cp native/audio.rs native/capture.rs "$work/"
echo 'mod capture; mod audio;' > "$work/lib.rs"
san=${FEO_SANITIZER:-}
case "$san" in
    "") flags= ;;
    address|thread) flags="-fsanitize=$san -g" ;;
    *) echo "Use address or thread with FEO_SANITIZER" >&2; exit 2 ;;
esac
if [ "$san" = thread ]; then
    target=aarch64-apple-darwin
    cat > "$work/Cargo.toml" <<'EOF'
[package]
name="audio_check"
edition="2024"
version="0.1.0"
[lib]
path="lib.rs"
crate-type=["staticlib"]
[profile.dev]
panic="abort"
opt-level=1
EOF
    (cd "$work" && CARGO_TARGET_DIR="$work/target" RUSTFLAGS=-Zsanitizer=thread \
        cargo +nightly build -q -Zbuild-std=std,panic_abort --target "$target")
    lib="$work/target/$target/debug/libaudio_check.a"
else
    lib="$work/audio.a"
    set --
    if [ "$san" = address ]; then set -- +nightly -Zsanitizer=address; fi
    rustc "$@" --crate-type=staticlib --edition=2024 -Cpanic=abort -Ctarget-cpu="$cpu" \
        -O -Dwarnings "$work/lib.rs" -o "$lib"
fi

run_suite() {
    if ! make -C "$tests" -j4 "B=$mode-tests" "CLANG=clang $flags '$lib'" "$@" > "$work/log" 2>&1; then
        cat "$work/log"
        exit 1
    fi
    awk '/^(audio callback statistics:|SPSC:|audren stereo:)|PASS$/' "$work/log"
}
trial() {
    clang $flags -O2 -mcpu="$cpu" -Wall -Werror -I "$tests" -I "$work" \
        "native/checks/${mode}_trials.c" "$@" -o "$work/trials"
    if command -v timeout >/dev/null 2>&1; then
        timeout 30 "$work/trials"
    else
        "$work/trials"
    fi
}

if [ "$mode" = capture ]; then
    trial > "$work/reference"
    "$install" adapt capture "$work"
    "$install" adapt audio "$work"
    trial -DFEO_CHECK "$lib" > "$work/result"
    test -s "$work/reference"
    cmp "$work/reference" "$work/result"
    echo 'Capture bit-exact, 200 trials × 6 rates × 4 channel layouts with 3 streams'
    echo 'SPSC concurrent wraparound passed with 100000 ordered samples'
    run_suite audio-input audio-in
    exit 0
fi

# Corrupt the second unit. A bad pin must prevent either file being adapted.
printf ' ' >> "$host/hle_audren.c"
if "$install" adapt audio "$work" 2>"$work/pin-error"; then
    echo 'Modified renderer accepted' >&2
    exit 1
fi
cmp engine/dm/host/hle_audio.c "$host/hle_audio.c"
cp engine/dm/host/hle_audren.c "$host/"
"$install" adapt audio "$work"

# Compile the upstream arithmetic unchanged, alongside the actual staged ABI.
src=engine/dm/host
{
cat <<'EOF'
#include <stdint.h>
#include <math.h>
#include <string.h>
enum { FRAME_MAX = 1024, DM_AUDIO_SINK_CHANNELS = 8 };
typedef struct { int32_t up_buf[8*(15+1024)]; uint32_t up_pos; } ar_t;
EOF
awk '/^void feo_audio_/' "$host/hle_audio.c"
awk '/^uint32_t feo_audio_sink/,/^uint32_t feo_audio_resample/' "$host/hle_audren.c"
awk '/^enum { RS_T = 16 };/ {show=1} /^static int capture\(/ {exit} show' "$src/hle_audren.c"
cat <<'EOF'
__attribute__((noinline))
static uint32_t reference_mix(ar_t *a, const int32_t *const *ch, uint32_t k,
        uint32_t samples, uint32_t rate, int16_t *dst, uint32_t *nonzero) {
EOF
awk '/Channel order front-left/ {show=1} /atomic_fetch_add\(&a->frames/ {exit} show' "$src/hle_audren.c"
cat <<'EOF'
    *nonzero = !!loud;
    return nout;
}
__attribute__((noinline))
static void reference_fold(const int16_t *scratch, int16_t *out, size_t n) {
    enum { CF = 32768, CC = 23167, CL = 8224, CB = 23167 };
EOF
awk '/^        for \(uint64_t i = 0; i < n; i\+\+\) {$/ {show=1} show && /frames -= n;/ {exit} show' "$src/hle_audio.c"
echo '}'
} > "$work/reference.h"
trial "$lib"
# Only mock AudioUnit and device property APIs. Exclude live output tests.
run_suite audren-layout audren-work audio-device run-audio-aux
echo 'Audio renderer, mocked CoreAudio device and silent stream tests passed'
