#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cpu=${FEO_CPU:-native}
repo=$PWD
nvn="$tmp/dm/gfx/nvn"
tests="$tmp/dm/gfx/tests"
mkdir -p "$nvn" "$tests"
for name in nvn_rows.h nvn_present_history.h nvn_aniso.h nvn_tex.h; do
    cp "engine/dm/gfx/nvn/$name" "$nvn/"
done
for name in nvn_present_history.h nvn_aniso.h; do
    sed -n '/^static inline/,$p' "$nvn/$name" | sed -E 's/(nvn_[a-z_]+)\(/ref_\1(/g'
done > "$tmp/reference.h"
"$repo/target/release/feo-install" adapt renderer "$tmp"
if "$repo/target/release/feo-install" adapt renderer "$tmp" 2>/dev/null; then
    echo 'Mismatched renderer ABI accepted' >&2
    exit 1
fi
for name in t_present_history.c t_aniso.c t_tbuf2d.m; do
    cp "engine/dm/gfx/tests/$name" "$tests/"
done
gfx="$tmp/dm/gfx"
cat > "$tmp/entry.rs" <<RUST
#[path = "$PWD/native/layout.rs"] mod layout;
#[path = "$PWD/native/renderer.rs"] mod renderer;
RUST
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -A dead_code --crate-type=staticlib "$tmp/entry.rs" -o "$tmp/renderer.a"
for test in "$gfx"/tests/*.c native/checks/renderer.c; do
    clang -mcpu="$cpu" -O2 -Wall -Werror -I"$gfx/nvn" -I"$tmp" "$test" "$tmp/renderer.a" -o "$tmp/check"
    "$tmp/check"
done
clang -mcpu="$cpu" -O2 -Wall -fobjc-arc "$gfx/tests/t_tbuf2d.m" "$tmp/renderer.a" -framework Metal -framework Foundation -o "$tmp/metal"
"$tmp/metal" >"$tmp/log" || { tail -20 "$tmp/log"; exit 1; }
tail -2 "$tmp/log"

# Optional race checks. Nightly needs rust-src and cached build-std packages.
# Point CC at a matching LLVM clang (e.g. Homebrew llvm@22).
if [ "${FEO_TSAN:-0}" = 1 ]; then
    cp native/renderer.rs "$tmp/"
    cat > "$tmp/Cargo.toml" <<'TOML'
[package]
name="renderer"
version="0.0.1"
edition="2024"
[lib]
path="renderer.rs"
crate-type=["staticlib"]
[profile.dev]
panic="abort"
TOML
    (
        cd "$tmp"
        RUSTFLAGS="-Zsanitizer=thread -Ctarget-cpu=$cpu" cargo +nightly build \
            --offline -Zbuild-std=std,panic_abort --target aarch64-apple-darwin
        "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Werror -fsanitize=thread \
            dm/gfx/tests/t_present_history.c target/aarch64-apple-darwin/debug/librenderer.a -o tsan
        ./tsan
    )
fi
