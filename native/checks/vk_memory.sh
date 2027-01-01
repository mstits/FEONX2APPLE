#!/bin/sh
# Compare the pinned and installed memory implementations with mock shared
# storage and texel textures. No GPU or driver is touched.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-memory.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
vk=engine/dm/gfx/vk
src=$vk/hle_vk.m
stage=$work/dm/gfx/vk
mkdir -p "$stage"
cp "$src" "$stage/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"

memory() {
    sed -n '/^\/\/ ---------- Memory and buffers/,/^\/\/ ---------- Images, views, samplers/p' "$1"
}
memory "$src" >"$work/reference.inc"
memory "$stage/hle_vk.m" >"$work/installed.inc"
# Check the big-stack convention as well as each function signature.
sed -En '/^VKB?\(/ { s/ \{.*$//; p; }' "$work/reference.inc" >"$work/entries.inc"
sed -En '/^VKB?_RUST\(/ { s/_RUST//; s/;$//; p; }' "$work/installed.inc" >"$work/adapted.inc"
test "$(grep -c '^VK(' "$work/entries.inc")" -eq 10
test "$(grep -c '^VKB(' "$work/entries.inc")" -eq 4
cmp "$work/entries.inc" "$work/adapted.inc"
sed -n '/^\/\/ ---------- Formats /,/^static int fmt_has_depth(/p' "$src" | sed '$d' >"$work/formats.inc"
sed -n '/^struct VkDeviceMemory_T /,/^struct VkBufferView_T /p
        /^static void \*zalloc(/p
        /^static void dedicated_req(/,/^}/p' "$src" >"$work/types.inc"
sed -n '/^static pthread_mutex_t g_vk_live_mu/,/^static void dtor_bview(/p
        /^static void vk_live_free_cb(/,/^}/p' "$vk/hle_vk_teardown.inc" >"$work/registry.inc"

cat >"$work/lib.rs" <<RS
#[path="$PWD/native/vk_format.rs"] mod vk_format;
#[path="$PWD/native/vk_caps.rs"] mod vk_caps;
#[path="$PWD/native/vk_memory.rs"] mod vk_memory;
RS

set --
lib=$work/memory.a
# Sanitizers require a clang version matching the nightly Rust runtime.
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    thread)
        # TSan requires matching instrumentation in Rust's standard library.
        san=-fsanitize=thread
        cat >"$work/Cargo.toml" <<'TOML'
[workspace]
[package]
name = "vk_memory_check"
version = "0.1.0"
edition = "2024"
[lib]
path = "lib.rs"
crate-type = ["staticlib"]
[profile.dev]
panic = "abort"
opt-level = 1
debug = false
TOML
        target=aarch64-apple-darwin
        (cd "$work" && CARGO_TARGET_DIR="$work/target" \
            RUSTFLAGS="-Zsanitizer=thread -Ctarget-cpu=$cpu -Dwarnings" \
            cargo +nightly build -q -j2 --offline --lib -Zbuild-std=std,panic_abort --target "$target")
        lib="$work/target/$target/debug/libvk_memory_check.a" ;;
    *) echo 'Use address or thread with FEO_SANITIZER' >&2; exit 2 ;;
esac
if [ "${FEO_SANITIZER:-}" != thread ]; then
    rustc "$@" --edition 2024 --crate-type=staticlib -O -Ctarget-cpu="$cpu" \
        -Dwarnings -Cpanic=abort "$work/lib.rs" -o "$lib"
fi
"${CC:-clang}" -O2 -mcpu="$cpu" -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -fobjc-arc $san -Iengine/dm/third_party/vulkan-headers/include -I"$work" \
    native/checks/vk_memory.m "$lib" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
