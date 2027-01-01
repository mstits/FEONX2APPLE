#!/bin/sh
# Run the pin and installed transfer paths against the same CPU-only
# encoder. A Rust driver supplies regions and compares every recorded call.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-transfer.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
staged=$work/dm/gfx/vk/hle_vk.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"

sed -n '/^\/\/ ---------- Formats /,/^static int fmt_has_depth(/p
        /^static int fmt_is_signed_int(/,/^}/p
        /^struct VkBuffer_T {/p
        /^struct VkImage_T {/,/int swap; };/p
        /^static uint32_t conv_ob(/p
        /^typedef struct .* c_copyb2i;$/p
        /^typedef struct .* c_copyi2b;$/p
        /^typedef struct .* c_blit;$/p
        /^typedef struct .* c_resolve;$/p
        /^enum { BLIT_FLOAT,/p
        /^_Static_assert(CV_R4G4 /,/^} conv_copy_params_t;/p' "$original" >"$work/types.inc"
sed -n '/^static uint32_t mip_dim(/,/^static void split_for_transfer(/ { /^static void split_for_transfer(/!p; }
        /^static void blit_image(/,/^static int clear_covers_attachment(/ { /^static int clear_covers_attachment(/!p; }
        /^static int conv_copy_setup(/,/^}/p
        /^static void conv_b2i(/,/^static void write_timestamp(/ { /^static void write_timestamp(/!p; }' \
    "$original" >"$work/reference.inc"
sed -n '/^            case C_COPYB2I:/,/^            }/p
        /^            case C_COPYI2B:/,/^            }/p' "$original" >"$work/commands.inc"
sed -n '/^\/\/ Vulkan image transfer bridge/,/^void feo_vk_encode_image(/p
        /^void feo_vk_encode_image(/,/^}/ { /^void feo_vk_encode_image(/!p; }
        /^\/\/ Vulkan buffer transfer bridge/,/^void feo_vk_encode_buffer(/p
        /^void feo_vk_encode_buffer(/,/^}/ { /^void feo_vk_encode_buffer(/!p; }' "$staged" >"$work/installed.inc"
sed -n '/case C_COPYB2I: transfer_buffer(/p; /case C_COPYI2B: transfer_buffer(/p' \
    "$staged" >"$work/adapted.inc"
test "$(wc -l <"$work/adapted.inc")" -eq 2

# Transfer and conversion shaders keep their exact source and ABI.
for shader in transfer conv; do
    range="/^static const char ${shader}_msl\\[\\] =/,/\";$/p"
    sed -n "$range" "$original" > "$work/source"
    sed -n "$range" "$staged" > "$work/result"
    test -s "$work/source"
    cmp "$work/source" "$work/result"
done

cc=${CC:-clang}
check() {
    san=$1
    shift
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        --crate-type=staticlib native/checks/vk_transfer.rs -o "$work/transfer.a"
    set --
    if [ "$san" = rust ]; then
        san=
        rt=$(rustc +nightly --print target-libdir)
        set -- "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
    fi
    "$cc" -O2 -Wall -Wextra -Werror -Wno-missing-field-initializers -mcpu="$cpu" -fobjc-arc \
        $san -I"$work" -Iengine/dm/third_party/vulkan-headers/include \
        native/checks/vk_transfer.m "$work/transfer.a" "$@" -Wl,-dead_strip -framework Foundation -o "$work/check"
    "$work/check"
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        flags="-fsanitize=address,undefined -fno-sanitize-recover=all"
        # Apple and nightly Rust use different ASan runtimes.
        if "$cc" --version | grep -q 'Apple clang'; then
            check "$flags"
            check rust +nightly -Zsanitizer=address -Coverflow-checks=yes
        else
            check "$flags" +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
