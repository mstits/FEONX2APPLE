#!/bin/sh
# Recording sinks only. Neither the Apple output nor any HID driver is linked.
set -eu
cd "$(dirname "$0")/../.."
cpu=${FEO_CPU:-native}
host=$PWD/engine/dm/host
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT

case ${FEO_SANITIZER:-} in
    "") flags= ;;
    address|thread) flags="-g -fsanitize=$FEO_SANITIZER" ;;
    *) echo 'Use address or thread with FEO_SANITIZER' >&2; exit 2 ;;
esac

set --
for name in init set_enabled route clear epoch enabled available suspend send actual level; do
    set -- "$@" "-Ddm_haptics_${name}=ref_dm_haptics_${name}"
done
clang -mcpu="$cpu" -O2 $flags "$@" -c "$host/hle_haptics.c" -o "$work/reference.o"

if [ "${FEO_SANITIZER:-}" = thread ]; then
    # TSan needs std instrumented too. Use a private crate and cached sources.
    cp native/haptics.rs "$work/lib.rs"
    cp native/checks/haptics.rs "$work/main.rs"
    cat > "$work/Cargo.toml" <<'TOML'
[package]
name = "haptic_check"
edition = "2024"
version = "0.1.0"
[lib]
path = "lib.rs"
crate-type = ["staticlib"]
[[bin]]
name = "trials"
path = "main.rs"
[profile.dev]
panic = "abort"
opt-level = 1
TOML
    cd "$work"
    target=aarch64-apple-darwin
    export CARGO_TARGET_DIR="$work/target"
    export RUSTFLAGS="-Ctarget-cpu=$cpu -Zsanitizer=thread -Dwarnings"
    cargo +nightly build --offline -q --lib -Zbuild-std=std,panic_abort --target "$target"
    cargo +nightly rustc --offline -q --bin trials -Zbuild-std=std,panic_abort --target "$target" \
        -- -C "link-arg=$work/target/$target/debug/libhaptic_check.a" -C "link-arg=$work/reference.o"
    "target/$target/debug/trials"
    exit
fi

build() {
    if [ "${FEO_SANITIZER:-}" = address ]; then set -- +nightly -Zsanitizer=address "$@"; fi
    rustc "$@" -Cpanic=abort -Ctarget-cpu="$cpu" -O -Dwarnings --edition=2024
}
build --crate-type staticlib native/haptics.rs -o "$work/libhaptics.a"
build native/checks/haptics.rs -C "link-arg=$work/reference.o" -C "link-arg=$work/libhaptics.a" -o "$work/trials"
"$work/trials"
clang -mcpu="$cpu" -O2 $flags -I"$host" "$host/tests/t_haptics.c" "$work/libhaptics.a" -o "$work/upstream"
"$work/upstream"
