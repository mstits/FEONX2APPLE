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
"$repo/target/release/feo-install" adapt renderer "$tmp"
if "$repo/target/release/feo-install" adapt renderer "$tmp" 2>/dev/null; then
    echo 'Mismatched renderer ABI accepted' >&2
    exit 1
fi
for name in t_present_history.c t_aniso.c t_tbuf2d.m; do
    cp "engine/dm/gfx/tests/$name" "$tests/"
done
gfx="$tmp/dm/gfx"
set --
for symbol in nvn_present_history_put nvn_present_history_get nvn_present_history_pacing \
              nvn_link_history_put nvn_link_history_get nvn_queue_history_put nvn_queue_history_get \
              nvn_aniso_floor nvn_aniso_tex nvn_aniso_env; do
    set -- "$@" "-D$symbol=ref_$symbol"
done
clang -mcpu="$cpu" -O2 -Wall -Werror -x c -Dstatic= -Dinline= "$@" \
    -include engine/dm/gfx/nvn/nvn_present_history.h -include engine/dm/gfx/nvn/nvn_aniso.h \
    -c /dev/null -o "$tmp/reference.o"
for unit in renderer layout; do
    rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -A dead_code \
        --crate-type=staticlib "native/$unit.rs" -o "$tmp/$unit.a"
done
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings native/checks/renderer.rs \
    -Clink-arg="$tmp/reference.o" -Clink-arg="$tmp/renderer.a" -o "$tmp/check"
"$tmp/check"
for test in "$gfx"/tests/*.c; do
    clang -mcpu="$cpu" -O2 -Wall -Werror "$test" "$tmp/renderer.a" -o "$tmp/check"
    "$tmp/check"
done
clang -mcpu="$cpu" -O2 -Wall -fobjc-arc "$gfx/tests/t_tbuf2d.m" "$tmp/renderer.a" "$tmp/layout.a" -framework Metal -framework Foundation -o "$tmp/metal"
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
