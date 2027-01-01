// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// The pinned SPIRV-Cross subset has no C API. Keep C++ objects, library
// calls and exceptions on this side of the ABI. Rust supplies each plan.
#include "vk_spirv.h"
#include "spirv_msl.hpp"
#include <cstdio>
#include <exception>
#include <optional>

namespace {
using namespace spirv_cross;

struct EntryOptions {
    const char *name;
    bool active_only, query_workgroup, flip_y;
};
struct Binding {
    uint32_t set, binding, count, buffer, texture, sampler, used;
    uint8_t kind;
    uint32_t dynamic_index;
};
struct Dynamic {
    uint32_t set, binding, index;
};
struct Plan {
    Binding *bindings;
    size_t count, argument_start;
    uint32_t discrete[8], discrete_count;
    Dynamic dynamic[32];
    uint32_t dynamic_count, offsets;
    uint32_t platform, major, minor, tier;
    bool decorations, one_as_two, native_texels, argument_buffers;
};
static_assert(sizeof(EntryOptions) == 16 && sizeof(Binding) == 36);
static_assert(sizeof(Plan) == 472 && offsetof(Plan, offsets) == 448);
static_assert(sizeof(vk_spirv_res) == 10 && sizeof(vk_spirv_entry) == 120 && sizeof(vk_spirv_result) == 272);
static_assert(spv::ExecutionModelVertex == 0 && spv::ExecutionModelFragment == 4 && spv::ExecutionModelGLCompute == 5);
static_assert(kPushConstDescSet == ~0u && kPushConstBinding == 0 && kArgumentBufferBinding == ~3u);
static_assert(CompilerMSL::Options::macOS == 1);
static_assert(uint32_t(CompilerMSL::Options::ArgumentBuffersTier::Tier1) == 0);

extern "C" bool feo_vk_msl_begin(void *, size_t, const char *, size_t, uint32_t, EntryOptions *);
extern "C" bool feo_vk_msl_workgroup(void *, bool, uint32_t, uint32_t, uint32_t);
extern "C" void feo_vk_msl_resource(void *, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t);
extern "C" bool feo_vk_msl_plan(void *, size_t, Plan *);
extern "C" void feo_vk_msl_finish(void *, const char *, size_t);

void compile_entry(void *ctx, CompilerMSL &comp, const EntryPoint &ep, const EntryOptions &entry) {
    const auto model = ep.execution_model;
    comp.set_entry_point(ep.name, model);
    auto active = comp.get_active_interface_variables();
    if (entry.active_only) comp.set_enabled_interface_variables(active);
    comp.rename_entry_point(ep.name, entry.name, model);
    if (entry.query_workgroup) {
        SpecializationConstant x, y, z;
        comp.get_work_group_size_specialization_constants(x, y, z);
        const bool special = x.id || y.id || z.id;
        auto size = [&](uint32_t i) {
            return special ? 0u : comp.get_execution_mode_argument(spv::ExecutionModeLocalSize, i);
        };
        if (!feo_vk_msl_workgroup(ctx, special, size(0), size(1), size(2))) return;
    }

    auto sr = comp.get_shader_resources(active);
    uint32_t group = 0;
    for (const auto *list : {&sr.uniform_buffers, &sr.storage_buffers, &sr.separate_images,
                             &sr.storage_images, &sr.separate_samplers, &sr.sampled_images}) {
        for (const auto &r : *list) {
            const auto &t = comp.get_type(r.type_id);
            feo_vk_msl_resource(ctx, comp.get_decoration(r.id, spv::DecorationDescriptorSet),
                comp.get_decoration(r.id, spv::DecorationBinding), group, uint32_t(t.array.size()),
                t.array.size() == 1 && t.array_size_literal[0] ? t.array[0] : 0u);
        }
        ++group;
    }
    Plan plan;
    if (!feo_vk_msl_plan(ctx, sr.push_constant_buffers.size(), &plan)) return;

    auto common = comp.get_common_options();
    common.vertex.flip_vert_y = entry.flip_y;
    comp.set_common_options(common);
    auto opts = comp.get_msl_options();
    opts.platform = static_cast<decltype(opts.platform)>(plan.platform);
    opts.msl_version = CompilerMSL::Options::make_msl_version(plan.major, plan.minor);
    opts.enable_decoration_binding = plan.decorations;
    opts.texture_1D_as_2D = plan.one_as_two;
    opts.texture_buffer_native = plan.native_texels;
    opts.argument_buffers = plan.argument_buffers;
    if (plan.tier != UINT32_MAX)
        opts.argument_buffers_tier = static_cast<decltype(opts.argument_buffers_tier)>(plan.tier);
    if (plan.offsets != UINT32_MAX) opts.dynamic_offsets_buffer_index = plan.offsets;
    comp.set_msl_options(opts);

    auto add = [&](const Binding &m) {
        MSLResourceBinding rb{};
        rb.stage = model;
        rb.desc_set = m.set;
        rb.binding = m.binding;
        rb.count = m.count;
        rb.msl_buffer = m.buffer;
        rb.msl_texture = m.texture;
        rb.msl_sampler = m.sampler;
        comp.add_msl_resource_binding(rb);
    };
    for (uint32_t i = 0; i < plan.discrete_count; ++i) comp.add_discrete_descriptor_set(plan.discrete[i]);
    for (size_t i = plan.argument_start; i < plan.count; ++i) add(plan.bindings[i]);
    for (uint32_t i = 0; i < plan.dynamic_count; ++i) {
        const auto &d = plan.dynamic[i];
        comp.add_dynamic_buffer(d.set, d.binding, d.index);
    }
    for (size_t i = 0; i < plan.argument_start; ++i) add(plan.bindings[i]);

    auto source = comp.compile();
    for (size_t i = 0; i < plan.count; ++i) {
        auto &m = plan.bindings[i];
        m.used = comp.is_msl_resource_binding_used(model, m.set, m.binding);
    }
    feo_vk_msl_finish(ctx, source.data(), source.size());
}
} // namespace

extern "C" bool feo_vk_cross(void *ctx, const uint32_t *words, size_t count, char *error) noexcept {
    try {
        // Enumeration returns copies without mutating the compiler. Reuse
        // that parse once, then isolate each subsequent accepted entry.
        std::optional<CompilerMSL> compiler(std::in_place, words, count);
        auto entries = compiler->get_entry_points_and_stages();
        for (const auto &ep : entries) {
            EntryOptions entry;
            if (!feo_vk_msl_begin(ctx, entries.size(), ep.name.data(), ep.name.size(), ep.execution_model, &entry)) continue;
            if (!compiler) compiler.emplace(words, count);
            compile_entry(ctx, *compiler, ep, entry);
            compiler.reset();
        }
        return true;
    } catch (const std::exception &e) {
        std::snprintf(error, 256, "%s", e.what());
    } catch (...) {
        std::snprintf(error, 256, "unknown SPIRV-Cross exception");
    }
    return false;
}
