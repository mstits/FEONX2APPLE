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
cp "$vk/vk_spirv.cpp" "$dest/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk_prepare "$work"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Set CXX to LLVM clang++ matching rustc +nightly for ASan.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Include the exact private functions from each copy in a separate TU.
# Only the reference's public symbols are renamed.
cat >"$work/compare.cpp" <<'CPP'
#include "vk_spirv.cpp"
#ifdef REFERENCE
#define RUN reference
#else
#define RUN adapted
#endif
extern "C" ptrdiff_t RUN(const uint32_t *raw, size_t count, uint32_t *out, size_t limit, size_t repeat) {
    size_t size = 0;
    for (size_t i = 0; i < repeat; ++i) {
#ifdef REFERENCE
        if (!validate_spirv(raw, count)) return 0;
        auto words = fix_strides(raw, count);
        strip_fn_names(words);
#else
        std::vector<uint32_t> words;
        int rc = feo_vk_prepare(raw, count, &words, resize_words);
        if (rc != 1) return rc;
#endif
        size = words.size();
        if (size > limit) return -1;
        if (i + 1 == repeat) std::copy(words.begin(), words.end(), out);
    }
    return size;
}
#ifndef REFERENCE
extern "C" int ref_translate(const void *, size_t, const char *, vk_spirv_result *);
extern "C" void ref_free(vk_spirv_result *);
extern "C" int reject_resize(const uint32_t *raw, size_t count) {
    return feo_vk_prepare(raw, count, nullptr, [](void *, size_t) -> uint32_t * { return nullptr; });
}
extern "C" bool check_shader(const uint32_t *raw, size_t count, int expected) {
    const char *key = "0123456789abcdef";
    vk_spirv_result a{}, b{};
    int x = ref_translate(raw, count * 4, key, &a);
    int y = vk_spirv_translate(raw, count * 4, key, &b);
    bool ok = x == expected && y == expected && a.count == expected && b.count == expected &&
              std::strcmp(a.error, b.error) == 0;
    if (ok && expected) {
        const auto &orig = a.entries[0], &port = b.entries[0];
        ok = orig.stage == 2 && port.stage == 2 &&
             std::memcmp(orig.wg, port.wg, sizeof(orig.wg)) == 0 &&
             std::strcmp(orig.msl, port.msl) == 0;
    }
    ref_free(&a);
    vk_spirv_free(&b);
    return ok;
}
#endif
CPP
cxx() {
    "${CXX:-clang++}" -std=c++17 -mcpu="$cpu" $san -I"$cross" "$@"
}
for side in original staged; do
    if [ "$side" = original ]; then
        cxx -O2 -Wall -Wextra -Werror -I"$vk" -DREFERENCE \
            -Dvk_spirv_translate=ref_translate -Dvk_spirv_free=ref_free \
            -c "$work/compare.cpp" -o "$work/$side.o"
    else
        cxx -O2 -Wall -Wextra -Werror -I"$dest" -I"$vk" \
            -c "$work/compare.cpp" -o "$work/$side.o"
    fi
done
# Compiler optimization isn't measured here. Keep its rebuild short.
(cd "$work" && cxx -O0 -c "$cross"/*.cpp)
ar rcs "$work/compare.a" "$work"/*.o
rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings \
    native/checks/vk_prepare.rs -Clink-arg="$work/compare.a" -lc++ -o "$work/check"
"$work/check"
