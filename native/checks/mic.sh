#!/bin/sh
# Link the production APIs without loading them. Execute only the separate
# fixture binary, in which cfg(test) replaces device and permission APIs.
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -r "$tmp"' EXIT
cpu=${FEO_CPU:-native}
mkdir "$tmp/checks"
cp native/mic.rs native/mic_usb.rs native/dualsense.rs "$tmp/"
cp native/checks/mic_mock.rs "$tmp/checks/"
printf '%s\n' 'mod dualsense;' 'mod mic;' 'mod mic_usb;' > "$tmp/lib.rs"
cd "$tmp"
rustc --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib lib.rs -o libmic.a
# Only the two incoming callbacks provided by audio_input.c may be unresolved.
clang -arch arm64 -dynamiclib -Wl,-dead_strip,-u,_dm_audio_input_platform_prepare \
    -Wl,-U,_dm_audio_input_process,-U,_dm_audio_input_route_changed libmic.a \
    -framework CoreAudio -framework CoreFoundation -framework AudioToolbox \
    -framework IOKit -framework AVFAudio -lobjc -o link-only.dylib
nm -gU link-only.dylib > exports
for name in device_available listen failed route_changed prepare start close session_release info; do
    grep -q " T _dm_audio_input_platform_${name}$" exports
done
grep -q ' T _dm_ds_usb_mic_enable$' exports
case "${FEO_SANITIZER:-}" in
    thread)
        # TSan requires a matching instrumented Rust standard library.
        cat > Cargo.toml <<'TOML'
[package]
name = "mic-check"
version = "0.1.0"
edition = "2024"
[lib]
path = "lib.rs"
[profile.test]
opt-level = 1
TOML
        CARGO_TARGET_DIR="$tmp/target" RUSTFLAGS="-Ctarget-cpu=$cpu -Dwarnings -Zsanitizer=thread" \
            cargo +nightly test --lib -q --no-run -Zbuild-std --target aarch64-apple-darwin
        find target/aarch64-apple-darwin/debug/deps -type f -name 'mic_check-*' -perm -100 -exec cp {} check \;
        ;;
    ""|address)
        set --
        if [ -n "${FEO_SANITIZER:-}" ]; then set -- +nightly -Zsanitizer=address; fi
        rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" --test lib.rs -o check
        ;;
    *) echo 'Use address or thread with FEO_SANITIZER' >&2; exit 2 ;;
esac
nm -u check > imports
if grep -Eq '_(AudioObject|AudioUnit|AudioOutputUnit|AudioComponent|IOService|IOIterator|IOHID|IOObject|AVAudioApplication)' imports; then
    echo 'Unexpected hardware binding in synthetic capture tests' >&2
    exit 1
fi
./check
echo 'Mock AUHAL: 200 capture, setup-failure and concurrent close trials. Mock USB: 200 x 16 scenarios.'
