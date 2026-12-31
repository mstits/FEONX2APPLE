//! Only the SPIRV-Cross C++ API and its exceptions stay on this side of the ABI.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let vk = tree.join("dm/gfx/vk");
    pinned(
        &vk.join("vk_spirv.h"),
        "6d00f058433367e4eda1890bebdc59f52551458f791b18da6ba5d586b4f0c0d0",
    )?;
    let path = vk.join("vk_spirv.cpp");
    // Pin the intermediate file too. Only accept the output of vk_prepare.
    let prepared = pinned(
        &path,
        "18552521e133798c601bad3014102dd4815005cffde53a4054865d4b88b2095f",
    )?;
    let start = prepared
        .find("extern \"C\" int feo_vk_prepare(")
        .context("Missing Vulkan preparation ABI")?;
    let end = prepared
        .find("bool is_ident_char(")
        .context("Missing Vulkan preparation boundary")?;
    let callback = prepared
        .get(start..end)
        .context("Invalid Vulkan preparation bridge")?;
    fs::write(path, format!("{HEAD}{callback}{BRIDGE}"))?;
    Ok(())
}

const HEAD: &str = r#"// FEONX2APPLE SPIRV-Cross adapter. Binding and translation policy in native/vk_msl.rs.
#include "vk_spirv.h"
#include "spirv_msl.hpp"
#include <cstdio>
#include <exception>
#include <vector>

namespace {
"#;

const BRIDGE: &str = r#"using namespace spirv_cross;

struct Input {
    uint32_t set, binding, kind, dimensions, count;
};
struct Binding {
    uint32_t set, binding, kind, count, slot, dynamic_index, used;
};
struct Layout {
    Binding *bindings;
    size_t count;
    uint32_t arg[8], pc, dynamic, arg_used, pc_used;
};
static_assert(sizeof(Input) == 20 && sizeof(Binding) == 28 && sizeof(Layout) == 64);
static_assert(sizeof(vk_spirv_res) == 10 && sizeof(vk_spirv_entry) == 120 && sizeof(vk_spirv_result) == 272);
static_assert(spv::ExecutionModelVertex == 0 && spv::ExecutionModelFragment == 4 && spv::ExecutionModelGLCompute == 5);

extern "C" const char *feo_vk_msl_begin(void *, size_t, const char *, size_t, uint32_t);
extern "C" bool feo_vk_msl_workgroup(void *, bool, uint32_t, uint32_t, uint32_t);
extern "C" bool feo_vk_msl_plan(void *, const Input *, size_t, size_t, Layout *);
extern "C" void feo_vk_msl_finish(void *, const Layout *, const char *, size_t);

void compile_entry(void *ctx, const std::vector<uint32_t> &words, const EntryPoint &ep, size_t total) {
    const auto model = ep.execution_model;
    const char *name = feo_vk_msl_begin(ctx, total, ep.name.data(), ep.name.size(), model);
    if (!name) return;

    CompilerMSL comp(words);
    comp.set_entry_point(ep.name, model);
    auto active = comp.get_active_interface_variables();
    if (total > 1) comp.set_enabled_interface_variables(active);
    comp.rename_entry_point(ep.name, name, model);
    if (model == spv::ExecutionModelGLCompute) {
        SpecializationConstant x, y, z;
        comp.get_work_group_size_specialization_constants(x, y, z);
        const bool special = x.id || y.id || z.id;
        auto size = [&](uint32_t i) {
            return special ? 0u : comp.get_execution_mode_argument(spv::ExecutionModeLocalSize, i);
        };
        if (!feo_vk_msl_workgroup(ctx, special, size(0), size(1), size(2))) return;
    }

    auto sr = comp.get_shader_resources(active);
    std::vector<Input> input;
    auto collect = [&](const auto &resources, uint32_t kind) {
        for (const auto &r : resources) {
            const auto &t = comp.get_type(r.type_id);
            input.push_back({comp.get_decoration(r.id, spv::DecorationDescriptorSet),
                comp.get_decoration(r.id, spv::DecorationBinding), kind, uint32_t(t.array.size()),
                t.array.size() == 1 && t.array_size_literal[0] ? t.array[0] : 0u});
        }
    };
    collect(sr.uniform_buffers, 'u');
    collect(sr.storage_buffers, 'b');
    collect(sr.separate_images, 't');
    collect(sr.storage_images, 't');
    collect(sr.separate_samplers, 's');
    collect(sr.sampled_images, 'c');
    Layout layout{};
    if (!feo_vk_msl_plan(ctx, input.data(), input.size(), sr.push_constant_buffers.size(), &layout)) return;

    auto common = comp.get_common_options();
    common.vertex.flip_vert_y = model == spv::ExecutionModelVertex;
    comp.set_common_options(common);
    auto opts = comp.get_msl_options();
    opts.platform = CompilerMSL::Options::macOS;
    opts.msl_version = CompilerMSL::Options::make_msl_version(2, 3);
    opts.enable_decoration_binding = true;
    opts.texture_1D_as_2D = true;
    opts.texture_buffer_native = true;
    bool arguments = false;
    for (auto slot : layout.arg) arguments |= slot != UINT32_MAX;
    if (arguments) {
        opts.argument_buffers = true;
        opts.argument_buffers_tier = CompilerMSL::Options::ArgumentBuffersTier::Tier1;
        if (layout.dynamic != UINT32_MAX) opts.dynamic_offsets_buffer_index = layout.dynamic;
    }
    comp.set_msl_options(opts);
    auto add_buffer = [&](uint32_t set, uint32_t binding, uint32_t slot) {
        MSLResourceBinding rb{};
        rb.stage = model;
        rb.desc_set = set;
        rb.binding = binding;
        rb.msl_buffer = slot;
        comp.add_msl_resource_binding(rb);
    };
    if (arguments) {
        for (uint32_t i = 0; i < 8; ++i)
            if (layout.arg[i] == UINT32_MAX) comp.add_discrete_descriptor_set(i);
        for (uint32_t i = 0; i < 8; ++i)
            if (layout.arg[i] != UINT32_MAX) add_buffer(i, kArgumentBufferBinding, layout.arg[i]);
        for (size_t i = 0; i < layout.count; ++i) {
            const auto &b = layout.bindings[i];
            if (b.dynamic_index != UINT32_MAX) comp.add_dynamic_buffer(b.set, b.binding, b.dynamic_index);
        }
    }
    for (size_t i = 0; i < layout.count; ++i) {
        const auto &b = layout.bindings[i];
        MSLResourceBinding rb{};
        rb.stage = model;
        rb.desc_set = b.set;
        rb.binding = b.binding;
        rb.count = b.count;
        rb.msl_buffer = rb.msl_texture = rb.msl_sampler = b.slot;
        comp.add_msl_resource_binding(rb);
    }
    if (layout.pc != UINT32_MAX) add_buffer(kPushConstDescSet, kPushConstBinding, layout.pc);

    auto source = comp.compile();
    for (size_t i = 0; i < layout.count; ++i) {
        auto &b = layout.bindings[i];
        b.used = comp.is_msl_resource_binding_used(model, b.set, b.binding);
    }
    for (uint32_t i = 0; i < 8; ++i)
        if (layout.arg[i] != UINT32_MAX && comp.is_msl_resource_binding_used(model, i, kArgumentBufferBinding))
            layout.arg_used |= 1u << i;
    if (layout.pc != UINT32_MAX)
        layout.pc_used = comp.is_msl_resource_binding_used(model, kPushConstDescSet, kPushConstBinding);
    feo_vk_msl_finish(ctx, &layout, source.data(), source.size());
}
} // namespace

extern "C" int feo_vk_cross(void *ctx, const uint32_t *raw, size_t count, char *error) noexcept {
    try {
        std::vector<uint32_t> words;
        int rc = feo_vk_prepare(raw, count, &words, resize_words);
        if (rc != 1) return rc;
        CompilerMSL probe(words);
        auto entries = probe.get_entry_points_and_stages();
        for (const auto &ep : entries) compile_entry(ctx, words, ep, entries.size());
        return 1;
    } catch (const std::exception &e) {
        std::snprintf(error, 256, "%s", e.what());
    } catch (...) {
        std::snprintf(error, 256, "unknown SPIRV-Cross exception");
    }
    return -2;
}
"#;
