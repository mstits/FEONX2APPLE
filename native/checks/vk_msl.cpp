#include "vk_spirv.h"
#include "spirv_msl.hpp"
#include <cassert>
#include <cstdio>
#include <cstring>

using namespace spirv_cross;
extern "C" int ref_translate(const void *, size_t, const char *, vk_spirv_result *);
extern "C" void ref_free(vk_spirv_result *);

static void compare(uint32_t i, const char *key = "0123456789abcdef") {
    const uint32_t code[] = {0x07230203, 0x10000, 0, 1, 0, 1u << 16};
    vk_spirv_result a{}, b{};
    fixture.calls.clear();
    int x = ref_translate(code, sizeof(code), key, &a);
    assert(!fixture.live);
    auto calls = fixture.calls;
    fixture.calls.clear();
    int y = vk_spirv_translate(code, sizeof(code), key, &b);
    assert(!fixture.live);
    if (x != y || a.count != b.count || std::strcmp(a.error, b.error) || calls != fixture.calls) {
        std::fprintf(stderr, "Vulkan fixture %u failed: %d/%d '%s' vs %d/%d '%s'\n",
                     i, x, a.count, a.error, y, b.count, b.error);
        std::abort();
    }
    if (fixture.fail_at) {
        assert(!x && !a.entries && !b.entries && !a.count && !b.count);
        assert(a.error == "synthetic phase " + std::to_string(fixture.fail_at));
    }
    for (int k = 0; k < a.count; ++k) {
        const auto &p = a.entries[k], &q = b.entries[k];
        assert(!std::strcmp(p.entry_key, q.entry_key) && !std::strcmp(p.metal_key, q.metal_key));
        assert(p.stage == q.stage && !std::memcmp(p.wg, q.wg, sizeof(p.wg)));
        assert(!std::strcmp(p.msl, q.msl));
        assert(bool(p.msl_dual) == bool(q.msl_dual));
        if (p.msl_dual) assert(!std::strcmp(p.msl_dual, q.msl_dual));
        assert(p.nres == q.nres);
        for (int j = 0; j < p.nres; ++j) {
            const auto &u = p.res[j], &v = q.res[j];
            assert(u.kind == v.kind && u.set == v.set && u.binding == v.binding);
            assert(u.slot == v.slot && u.count == v.count && u.arg_id == v.arg_id);
        }
    }
    ref_free(&a);
    vk_spirv_free(&b);
    vk_spirv_free(&b);
    assert(!b.entries && !b.count);
}

static void add(SmallVector<Resource> &list, uint32_t s, uint32_t b, uint32_t n, bool literal = true) {
    Type type;
    if (n != 1) type = {{n}, {uint32_t(literal)}};
    uint32_t i = uint32_t(fixture.descriptors.size());
    fixture.descriptors.push_back({s, b, type});
    list.push_back({i, i});
}

int main() {
    vk_spirv_free(nullptr);
    assert(!vk_spirv_translate(nullptr, 0, nullptr, nullptr));
    compare(0);
    compare(0, nullptr);
    compare(0, "short");
    for (uint32_t i = 0; i < 256; ++i) {
        fixture = {};
        fixture.seed = i;
        fixture.entries.push_back({"fragment_" + std::to_string(i), spv::ExecutionModelFragment});
        auto &r = fixture.resources;
        fixture.source = "fast::min(1) fast::max(2) fast::clamp(3) fast::normalize(4)\n"
            "_fast::min(1) 3fast::max(2) xfast::normalize(3) fast::clamp (4) fast::sqrt(5)\n";
        fixture.source += std::string(i, ' ') + "float4 frag0 [[color(0)]];\n";
        fixture.source += i & 8 ? "half4 " : "float4 ";
        fixture.source += "frag1\t[[color(1)]];\n";
        if (i & 16) fixture.source += "float4 extra [[color(2)]];\n";
        if (i & 32) fixture.source += "float4 again [[color(01)]]; [[color(a)]] [[color(12x]]\n";
        if (i & 64) fixture.source += "spvDynamicOffsets\n";
        if (i & 128) fixture.source += "vk_0123456789abcdef fast::min(fast::max(q))\n";
        compare(i);

        r.push_constant_buffers.resize(i % 2);
        for (uint32_t j = 0; j < 4 + i % 45; ++j) {
            SmallVector<Resource> *lists[] = {&r.uniform_buffers, &r.storage_buffers, &r.separate_images,
                             &r.storage_images, &r.separate_samplers};
            auto &list = *lists[(i + j) % 5];
            add(list, (3 * j + i) % 8, 127 - j, j % 3 ? 1 : 1 + (j + i) % 35);
        }
        add(r.storage_buffers, i % 8, 127, 1);
        compare(i);
        add(r.sampled_images, (i + 3) % 8, 0, 1 + i % 18);
        compare(i);

        fixture.resources = {};
        for (uint32_t j = 0; j < 28 + i % 9; ++j) add(r.uniform_buffers, i % 8, j, 1);
        compare(i);
        fixture.resources = {};
        add(r.separate_images, 0, 0, 15 + i % 17);
        add(r.sampled_images, 1, 1, 1 + i % 4);
        compare(i);

        fixture.resources = {};
        switch (i % 8) {
            case 0: add(r.separate_images, 8, 0, 1); break;
            case 1: add(r.separate_images, 1, 128, 1); break;
            case 2: add(r.separate_images, 1, 127, 0); break;
            case 3: add(r.separate_images, 1, 127, 4097); break;
            case 4: add(r.separate_images, 1, 127, 4096); break;
            case 5: add(r.storage_images, 2, 126, 5, false); break;
            case 6:
                add(r.separate_samplers, 0, 0, 2);
                fixture.descriptors.back().type.array.push_back(2);
                break;
            default: r.push_constant_buffers.resize(2);
        }
        compare(i);

        fixture.resources = {};
        fixture.entries.push_back({"compute_" + std::to_string(i), spv::ExecutionModelGLCompute});
        fixture.entries.push_back({"vertex", spv::ExecutionModelVertex});
        fixture.entries.push_back({"unknown", static_cast<spv::ExecutionModel>(6)});
        fixture.workgroup[1] = i % 3 ? 65535 : 65536;
        fixture.special = i % 5 == 0;
        compare(i);
        fixture.fail = "vertex";
        compare(i);
        fixture.entries = {{"compute", spv::ExecutionModelGLCompute}};
        fixture.workgroup[2] = i;
        compare(i);

        // All eight sets require argument buffers. Exercise all 32 dynamic
        // offsets, optional push constants and the multi-entry cleanup path.
        fixture = {};
        fixture.seed = i;
        fixture.entries = {{"first", spv::ExecutionModelVertex}, {"second", spv::ExecutionModelGLCompute}};
        fixture.source = "spvDynamicOffsets";
        fixture.workgroup[0] = i + 1;
        r.push_constant_buffers.resize(i % 2);
        for (uint32_t set = 0; set < 8; ++set) {
            add(r.separate_images, set, 127, 32 + (i + set) % 128);
            for (uint32_t b = 0; b < 4; ++b)
                add((set + b + i) % 2 ? r.uniform_buffers : r.storage_buffers, set, b, 1);
        }
        compare(i);
        for (fixture.fail_at = 1; fixture.fail_at <= 6; ++fixture.fail_at) compare(i);

        // The pinned reference only catches standard exceptions. Check the
        // catch-all guard independently, including the previous entry's data.
        const uint32_t code[] = {0x07230203, 0x10000, 0, 1, 0, 1u << 16};
        vk_spirv_result out{};
        assert(!vk_spirv_translate(code, sizeof(code), "0123456789abcdef", &out));
        assert(!std::strcmp(out.error, "unknown SPIRV-Cross exception"));
        assert(!out.entries && !out.count && !fixture.live);
        vk_spirv_free(&out);
    }
    std::puts("Vulkan MSL matched 4,096 synthetic compiler cases and caught 256 nonstandard exceptions");
}
