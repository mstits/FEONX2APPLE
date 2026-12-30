#!/bin/sh
# Compare queue ownership, lifecycle, wakeups and samples against the pin.
# No microphone implementation or live audio test entry point is linked.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=$PWD/engine/dm/host
lib="$work/libinput.a"
mkdir -p "$work/host/tests" "$work/home"
cp native/input_stream.rs native/capture.rs "$work/"
# Link a clock fault injector exclusively into the synthetic test binary.
cat >> "$work/input_stream.rs" <<'RS'
#[unsafe(no_mangle)]
unsafe extern "C" fn invalidate_capture_clock() {
    unsafe { (*PRODUCER.clock.get()).next_output = f64::NEG_INFINITY; }
}
RS
printf '%s\n' 'mod capture;' 'mod input_stream;' > "$work/lib.rs"
cp "$host/audio_input.h" "$host/audio_input.c" "$work/host/"
cp "$host/tests/t_audio_input.c" "$work/host/tests/"
san=${FEO_SANITIZER:-}
case "$san" in
    "") flags= ;;
    address|thread) flags="-g -fsanitize=$san" ;;
    *) echo 'Use address or thread with FEO_SANITIZER' >&2; exit 2 ;;
esac

# The race detector requires rebuilding std with matching instrumentation.
if [ "$san" = thread ]; then
    cp native/checks/input_stream.rs "$work/trial.rs"
    cat > "$work/Cargo.toml" <<'TOML'
[package]
name="stream_check"
edition="2024"
version="0.1.0"
[lib]
path="lib.rs"
crate-type=["staticlib"]
[[bin]]
name="trial"
path="trial.rs"
[profile.dev]
panic="abort"
opt-level=1
TOML
    target=aarch64-apple-darwin
    cd "$work"
    export CARGO_TARGET_DIR="$work/target"
    export RUSTFLAGS="-Ctarget-cpu=$cpu -Zsanitizer=thread -Dwarnings"
    cargo +nightly build -q --lib -Zbuild-std=std,panic_abort --target "$target"
    cargo +nightly rustc -q --bin trial -Zbuild-std=std,panic_abort --target "$target" \
        -- -C "link-arg=$work/target/$target/debug/libstream_check.a"
    env -i HOME="$work/home" DM_MIC=1 PATH=/usr/bin:/bin "target/$target/debug/trial" races
    echo '200 producer detach/close races passed under ThreadSanitizer'
    exit 0
fi

build() {
    if [ "$san" = address ]; then set -- +nightly -Zsanitizer=address "$@"; fi
    rustc "$@" -Cpanic=abort -Ctarget-cpu="$cpu" -O -Dwarnings --edition=2024
}
run() {
    env -i PATH=/usr/bin:/bin HOME="$work/home" TMPDIR="$work" DM_AUDIO=0 "$@" \
        2>"$work/log" || { tail -30 "$work/log" >&2; exit 1; }
}
build --crate-type=staticlib "$work/lib.rs" -o "$lib"
clang $flags -mcpu="$cpu" -O2 -c "$host/audio_input.c" -o "$work/reference.o"
for side in reference native; do
    if [ "$side" = reference ]; then
        stream="$work/reference.o"
    else
        stream=$lib
    fi
    build native/checks/input_stream.rs -C "link-arg=$stream" -o "$work/check"
    run DM_MIC=1 DM_MIC_GAIN=1.375 "$work/check" > "$work/$side.events"
    run DM_MIC=1 "$work/check" races

    # Upstream t_audio_input includes its C implementation directly. Keep
    # its private layout and helpers for the rollover and gain assertions.
    # In the native build all public stream calls resolve to Rust.
    if [ "$side" = native ]; then
        sed '/^int dm_audio_input_available(/,$d' "$host/audio_input.c" > "$work/host/audio_input.c"
    fi
    sed -i '' 's/^static uint64_t monotonic_ns(/uint64_t monotonic_ns(/' "$work/host/audio_input.c"
    clang $flags -O2 -mcpu="$cpu" -Dmain=fixture_main -c "$work/host/tests/t_audio_input.c" -o "$work/mock.o"
    set --
    if [ "$side" = native ]; then set -- --cfg feo_host -C "link-arg=$lib"; fi
    build native/checks/capture_trials.rs '--check-cfg=cfg(feo_host)' -C "link-arg=$work/mock.o" "$@" -o "$work/check"
    run DM_MIC=1 DM_MIC_GAIN=1.375 "$work/check" > "$work/$side.pcm"
    run DM_MIC=1 "$work/check" stress
done
for name in events pcm; do
    test -s "$work/reference.$name"
    cmp "$work/reference.$name" "$work/native.$name"
done
echo '200 lifecycle sequences x 128 actions, 200 detach races and 4800 multichannel capture trials matched'
clang -O1 -g -Wall -Werror -Wno-unused-function -Wno-unused-variable -fsanitize=address,undefined \
    "$work/host/tests/t_audio_input.c" "$lib" -o "$work/queues"
run "$work/queues"

clang $flags -O1 -Wall -Werror -Wno-unused-function -I"$host" \
    "$host/tests/t_audio_in.c" "$host/hle_bigstack.c" "$lib" \
    -framework AudioToolbox -framework CoreAudio -framework CoreFoundation -o "$work/in"
run "$work/in"

# Stop before the first output lifecycle test. The only two exposed tests
# call au_render with local PCM arrays and never start an AudioUnit.
sed -e '/^static int test_output_lifetime(/,$d' \
    -e 's/^static int test_buffer_layout/int test_buffer_layout/' \
    -e 's/^static int test_surround_output/int test_surround_output/' \
    "$host/tests/t_audio.c" > "$work/host/tests/silent.c"
clang $flags -I"$host" -I"$host/tests" -O2 -c "$work/host/tests/silent.c" -o "$work/silent.o"
clang $flags -I"$host" -O2 -c "$host/hle_bigstack.c" -o "$work/stack.o"
clang $flags -O2 -c "$host/tests/audio_input_platform_stub.c" -o "$work/stub.o"
build native/checks/input_stream_silent.rs -C "link-arg=$work/silent.o" -C "link-arg=$work/stack.o" \
    -C "link-arg=$work/stub.o" -C "link-arg=$lib" -lframework=AudioToolbox -lframework=CoreAudio \
    -lframework=CoreFoundation -o "$work/silent"
run DM_MIC=1 "$work/silent" > "$work/layout"
echo '200 silent t_audio buffer layout, surround and muted stub passes'
