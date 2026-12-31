// Deterministic SPIRV-Cross test double. Both bridges see identical reflection
// data, source bytes and usage flags. Capture the actual API calls for comparison.
#pragma once
#include <cstdint>
#include <stdexcept>
#include <string>
#include <vector>

namespace spv {
enum ExecutionModel : uint32_t { ExecutionModelVertex = 0, ExecutionModelFragment = 4, ExecutionModelGLCompute = 5 };
enum Decoration { DecorationDescriptorSet, DecorationBinding };
enum ExecutionMode { ExecutionModeLocalSize };
}
namespace spirv_cross {
template <class T> using SmallVector = std::vector<T>;
constexpr uint32_t kPushConstDescSet = ~0u, kPushConstBinding = 0, kArgumentBufferBinding = ~3u;
struct EntryPoint { std::string name; spv::ExecutionModel execution_model; };
struct SpecializationConstant { uint32_t id = 0; };
struct Resource { uint32_t id, type_id; };
struct Type { std::vector<uint32_t> array, array_size_literal; };
struct Descriptor { uint32_t set, binding; Type type; };
struct ShaderResources {
    SmallVector<Resource> push_constant_buffers, uniform_buffers, storage_buffers,
        separate_images, storage_images, separate_samplers, sampled_images;
};
struct MSLResourceBinding {
    uint32_t stage, desc_set, binding, count, msl_buffer, msl_texture, msl_sampler;
};
struct Fixture {
    std::vector<EntryPoint> entries;
    std::vector<Descriptor> descriptors;
    std::vector<uint32_t> calls;
    ShaderResources resources;
    std::string source, fail;
    uint32_t seed = 0, workgroup[3] = { 1, 1, 1 };
    bool special = false;
    uint32_t fail_at = 0;
    int live = 0;
};
inline Fixture fixture;

struct CompilerGLSL {
    struct Options { struct { bool flip_vert_y; } vertex; };
    Options get_common_options() { return {}; }
    void set_common_options(Options o) { fixture.calls.push_back(o.vertex.flip_vert_y); }
};
struct CompilerError : std::runtime_error { using std::runtime_error::runtime_error; };
struct CompilerMSL : CompilerGLSL {
    struct Options {
        enum { macOS = 1 };
        enum class ArgumentBuffersTier { Tier1 = 0, Tier2 = 1 };
        uint32_t platform, msl_version, dynamic_offsets_buffer_index = 23;
        bool enable_decoration_binding, texture_1D_as_2D, texture_buffer_native, argument_buffers;
        // Distinct sentinels for fields the caller should leave alone.
        ArgumentBuffersTier argument_buffers_tier = ArgumentBuffersTier::Tier2;
        static uint32_t make_msl_version(uint32_t a, uint32_t b) { return 100 * a + b; }
    };
    std::string entry, name;
    explicit CompilerMSL(const std::vector<uint32_t> &) { ++fixture.live; }
    ~CompilerMSL() { --fixture.live; }
    void check(uint32_t phase) const {
        if (entry == "second" && fixture.fail_at == phase)
            throw std::runtime_error("synthetic phase " + std::to_string(phase));
    }
    auto get_entry_points_and_stages() { return fixture.entries; }
    void set_entry_point(const std::string &e, uint32_t model) {
        entry = e;
        fixture.calls.insert(fixture.calls.end(), {103, model});
        check(1);
    }
    void rename_entry_point(const std::string &, const std::string &n, uint32_t) { name = n; }
    int get_active_interface_variables() { return 7; }
    void set_enabled_interface_variables(int n) { fixture.calls.push_back(n); }
    void get_work_group_size_specialization_constants(SpecializationConstant &x, SpecializationConstant &, SpecializationConstant &) {
        fixture.calls.push_back(104);
        check(2);
        x.id = fixture.special;
    }
    uint32_t get_execution_mode_argument(spv::ExecutionMode, uint32_t i) { return fixture.workgroup[i]; }
    ShaderResources get_shader_resources(int) { check(3); return fixture.resources; }
    const Type &get_type(uint32_t i) const { return fixture.descriptors.at(i).type; }
    uint32_t get_decoration(uint32_t i, spv::Decoration d) const {
        auto &r = fixture.descriptors.at(i);
        return d == spv::DecorationBinding ? r.binding : r.set;
    }
    Options get_msl_options() { return {}; }
    void set_msl_options(const Options &o) {
        check(4);
        fixture.calls.insert(fixture.calls.end(), {o.platform, o.msl_version, o.dynamic_offsets_buffer_index,
            o.enable_decoration_binding, o.texture_1D_as_2D, o.texture_buffer_native, o.argument_buffers,
            uint32_t(o.argument_buffers_tier)});
    }
    void add_discrete_descriptor_set(uint32_t s) { fixture.calls.insert(fixture.calls.end(), {100, s}); }
    void add_dynamic_buffer(uint32_t s, uint32_t b, uint32_t i) {
        fixture.calls.insert(fixture.calls.end(), {101, s, b, i});
    }
    void add_msl_resource_binding(MSLResourceBinding b) {
        check(5);
        fixture.calls.insert(fixture.calls.end(), {102, b.stage, b.desc_set, b.binding, b.count,
            b.msl_buffer, b.msl_texture, b.msl_sampler});
    }
    bool is_msl_resource_binding_used(uint32_t, uint32_t s, uint32_t b) {
        check(6);
        return !(fixture.seed & 1) || (fixture.seed + 5 * s + b) % 4 != 0;
    }
    std::string compile() {
        if (entry == "second" && fixture.fail_at == 7) throw 7;
        if (fixture.fail == entry) throw CompilerError("synthetic compilation error");
        return name + "\n" + fixture.source + "\n" + name;
    }
};
}
