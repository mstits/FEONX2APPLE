#!/bin/sh
# Exercise the hardware-free host suites and benchmark the Rust audio kernels.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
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
    cp "native/checks/${mode}_trials.rs" "$work/trials.rs"
    cat > "$work/Cargo.toml" <<'EOF'
[package]
name="audio_check"
edition="2024"
version="0.1.0"
[lib]
path="lib.rs"
crate-type=["staticlib"]
[[bin]]
name="trials"
path="trials.rs"
[profile.dev]
panic="abort"
opt-level=1
EOF
    (cd "$work" && CARGO_TARGET_DIR="$work/target" RUSTFLAGS=-Zsanitizer=thread \
        cargo +nightly build --lib -q -Zbuild-std=std,panic_abort --target "$target")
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
trial_build() {
    if [ "$san" = thread ]; then
        (cd "$work" && CARGO_TARGET_DIR="$work/target" RUSTFLAGS=-Zsanitizer=thread \
            cargo +nightly rustc -q --bin trials -Zbuild-std=std,panic_abort --target "$target" \
            -- '--check-cfg=cfg(feo_host)' "$@")
        cp "$work/target/$target/debug/trials" "$work/trials"
    else
        if [ "$san" = address ]; then set -- +nightly -Zsanitizer=address "$@"; fi
        rustc "$@" --edition=2024 -Dwarnings -Cpanic=abort -O -Ctarget-cpu="$cpu" \
            "native/checks/${mode}_trials.rs" -o "$work/trials"
    fi
}

trial_run() {
    if command -v timeout >/dev/null 2>&1; then
        timeout 30 "$work/trials" "$@"
    else
        "$work/trials" "$@"
    fi
}

capture_trials() {
    # Expose the fixture clock and timer for deterministic diagnostic samples.
    # t_audio_input provides in-process stubs for every recording platform hook.
    sed -i '' -e '/^static uint64_t monotonic_ns(/s/^static //' \
        -e '/^static feo_capture_clock capture_clock;/s/^static //' "$host/audio_input.c"
    clang $flags -O2 -mcpu="$cpu" -Wall -Werror -Dmain=mock_suite \
        -c "$tests/t_audio_input.c" -o "$work/input.o"
    trial_build -C link-arg="$work/input.o" "$@"
    DM_MIC=1 DM_MIC_GAIN=1.375 trial_run
    DM_MIC=1 trial_run stress
}

if [ "$mode" = capture ]; then
    capture_trials > "$work/reference"
    cp engine/dm/host/audio_input.c "$host/"
    "$install" adapt capture "$work"
    "$install" adapt audio "$work"
    capture_trials --cfg feo_host -C link-arg="$lib" > "$work/result"
    test -s "$work/reference"
    cmp "$work/reference" "$work/result"
    echo 'Capture bit-exact, 200 trials × 6 rates × 4 channel layouts with 3 streams'
    echo 'SPSC concurrent wraparound passed with 100000 ordered samples'
    run_suite audio-input audio-in
    exit 0
fi

# Export only the fixtures used by the comparison. Both versions take the
# same SDK command list and traverse the same hardware-free test interfaces.
# Expose original entry points without changing the arithmetic or loop bodies.
fixtures() {
    prefix=$1
    shift
    # Both comparison dylibs must share the Rust executable's sanitizer runtime.
    # A second copy from Clang would install conflicting interceptors.
    if [ -n "$san" ]; then
        case "$san" in address) kind=asan ;; thread) kind=tsan ;; esac
        rt="$(rustc +nightly --print target-libdir)"
        set -- "$@" -fno-sanitize-link-runtime "$rt/librustc-nightly_rt.$kind.dylib"
    fi
    sed -i '' -e '/^static ar_t g_ar\[/s/^static //' \
        -e '/^static uint32_t up_3_2(/s/^static //' -e '/^static inline uint32_t up_3_2(/s/^static inline //' \
        -e '/^static int capture(/s/^static //' "$host/hle_audren.c"
    sed -i '' '/^static void pull_device(/s/^static //' "$host/hle_audio.c"
    clang $flags -O2 -mcpu="$cpu" -I"$host" -dynamiclib -Dcapture="${prefix}_sink" \
        -Dg_ar="${prefix}_ar" -Dup_3_2="${prefix}_fir" -Wl,-dead_strip \
        -Wl,-exported_symbol,_"$prefix"_sink,-exported_symbol,_"$prefix"_ar \
        -Wl,-exported_symbol,_"$prefix"_fir -Xclang -fdump-record-layouts \
        "$tests/t_audren_layout.c" "$@" -o "$work/${prefix}_renderer.dylib" >"$work/renderer.layout"
    clang $flags -O2 -mcpu="$cpu" -I"$host" -dynamiclib -Dpull_device="${prefix}_pull" \
        -Wl,-exported_symbol,_"$prefix"_pull,-dead_strip -Xclang -fdump-record-layouts \
        "$tests/t_audio_device.c" "$host/hle_bigstack.c" "$host/audio_input.c" \
        "$tests/audio_input_platform_stub.c" "$@" -framework AudioToolbox -framework CoreAudio \
        -framework CoreFoundation -o "$work/${prefix}_device.dylib" >"$work/device.layout"
    # Fail before FFI if an SDK or compiler changes the private arm64 records.
    for field in '16576 frames' '16584 nonsilent' '16624 up_buf' '49872 up_pos'; do
        check_field "$field" "$work/renderer.layout"
    done
    for field in '72 ch' '84 sink_pcm' '88 dev_ch' '92 state' '96 vol' '3704 staged' '11384 staged_pos' '11392 staged_size'; do
        check_field "$field" "$work/device.layout"
    done
    grep -q 'sizeof=115576, align=8' "$work/renderer.layout"
    grep -q 'sizeof=11704, align=8' "$work/device.layout"
}

check_field() {
    if ! grep -Eq "^[[:space:]]*${1% *} +[|].* ${1#* }$" "$2"; then
        echo "Unexpected audio fixture layout for $1" >&2
        exit 1
    fi
}

fixtures c
cp engine/dm/host/hle_audio.c engine/dm/host/hle_audren.c "$host/"
# Corrupt the second unit. A bad pin must prevent either file being adapted.
printf ' ' >> "$host/hle_audren.c"
if "$install" adapt audio "$work" 2>"$work/pin-error"; then
    echo 'Modified renderer accepted' >&2
    exit 1
fi
cmp engine/dm/host/hle_audio.c "$host/hle_audio.c"
cp engine/dm/host/hle_audren.c "$host/"
"$install" adapt audio "$work"

# Leave the installed wrappers untouched for the upstream tests.
cp "$host/hle_audio.c" "$host/hle_audren.c" "$work/"
fixtures rust "$lib"
cp "$work/hle_audio.c" "$work/hle_audren.c" "$host/"
trial_build -C link-arg="$work/c_renderer.dylib" -C link-arg="$work/c_device.dylib" \
    -C link-arg="$work/rust_renderer.dylib" -C link-arg="$work/rust_device.dylib" \
    -C link-arg="$lib"
trial_run
# Only mock AudioUnit and device property APIs. Exclude live output tests.
run_suite audren-layout audren-work audio-device run-audio-aux
echo 'Audio renderer, mocked CoreAudio device and silent stream tests passed'
