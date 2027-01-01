#!/bin/sh
# Compare the raw passes and run both bridges through the vendored compiler.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-prepare.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
vk=$PWD/engine/dm/gfx/vk
cross=$PWD/engine/dm/third_party/spirv-cross
dest="$work/dm/gfx/vk"
mkdir -p "$dest"
cp "$vk/vk_spirv.cpp" "$vk/vk_spirv.h" "$dest/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk_msl "$work"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Set CXX to LLVM clang++ matching rustc +nightly for ASan.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Expose only the pinned private passes. The Rust driver owns input
# generation, alignment, output comparison, failure injection and timing.
cat >"$work/compare.cpp" <<'CPP'
#include "vk_spirv.cpp"
extern "C" ptrdiff_t reference(const uint32_t *raw, size_t count, uint32_t *out,
                               size_t limit, size_t repeat) noexcept {
    try {
        size_t size = 0;
        for (size_t i = 0; i < repeat; ++i) {
            if (!validate_spirv(raw, count)) return 0;
            auto words = fix_strides(raw, count);
            strip_fn_names(words);
            size = words.size();
            if (size > limit) return -1;
            if (i + 1 == repeat) std::copy(words.begin(), words.end(), out);
        }
        return size;
    } catch (...) {
        return -1;
    }
}
CPP
cxx() {
    "${CXX:-clang++}" -std=c++17 -mcpu="$cpu" $san -I"$cross" "$@"
}
cxx -O2 -Wall -Wextra -Werror -I"$vk" \
    -Dvk_spirv_translate=ref_translate -Dvk_spirv_free=ref_free \
    -c "$work/compare.cpp" -o "$work/original.o"
cxx -O2 -Wall -Wextra -Werror -I"$dest" -c "$dest/vk_spirv.cpp" -o "$work/staged.o"
# Compiler optimization isn't measured here. Keep its rebuild short.
(cd "$work" && cxx -O0 -c "$cross"/*.cpp)
ar rcs "$work/compare.a" "$work"/*.o
rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings \
    native/checks/vk_prepare.rs -Clink-arg="$work/compare.a" -lc++ -o "$work/check"
"$work/check"
