// Deterministic SPIRV-Cross test double. Both bridges see identical reflection
// data, source bytes and usage flags. Capture the actual API calls for comparison.
#pragma once
#include <cstdint>
#include <initializer_list>
#include <stdexcept>
#include <string>
#include <vector>

namespace spv {
enum ExecutionModel : uint32_t { ExecutionModelVertex = 0, ExecutionModelFragment = 4, ExecutionModelGLCompute = 5 };
enum Decoration { DecorationDescriptorSet, DecorationBinding };
enum ExecutionMode { ExecutionModeLocalSize };
}
namespace spirv_cross {
// Read-only views into the Rust fixture, valid for one translation.
template <class T> struct SmallVector {
    const T *data;
    size_t count;
    const T *begin() const { return data; }
    const T *end() const { return count ? data + count : data; }
    size_t size() const { return count; }
    const T &operator[](size_t i) const { return data[i]; }
    bool empty() const { return count == 0; }
};
constexpr uint32_t kPushConstDescSet = ~0u, kPushConstBinding = 0, kArgumentBufferBinding = ~3u;
struct EntryPoint { std::string name; spv::ExecutionModel execution_model; };
struct SpecializationConstant { uint32_t id = 0; };
struct Resource { uint32_t id, type_id; };
struct Type { SmallVector<uint32_t> array, array_size_literal; };
struct Descriptor { uint32_t set, binding; Type type; };
struct ShaderResources {
    SmallVector<Resource> push_constant_buffers, uniform_buffers, storage_buffers,
        separate_images, storage_images, separate_samplers, sampled_images;
};
struct MSLResourceBinding {
    uint32_t stage, desc_set, binding, count, msl_buffer, msl_texture, msl_sampler;
};
struct Entry { const char *name; spv::ExecutionModel model; };
struct Fixture {
    SmallVector<Entry> entries;
    SmallVector<Descriptor> descriptors;
    ShaderResources resources;
    const char *source, *fail;
    uint32_t seed, workgroup[3], fail_at;
    bool special;
};
static_assert(sizeof(Fixture) == 184 && sizeof(Descriptor) == 40);

extern "C" const Fixture *vk_fixture();
extern "C" void vk_lifetime(int);
extern "C" void vk_trace(const uint32_t *, size_t);
inline void record(std::initializer_list<uint32_t> values) {
    vk_trace(values.begin(), values.size());
}

struct CompilerGLSL {
    struct Options { struct { bool flip_vert_y; } vertex; };
    Options get_common_options() { return {}; }
    void set_common_options(Options o) { record({o.vertex.flip_vert_y}); }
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
    const Fixture &fixture = *vk_fixture();
    std::string entry, name;
    explicit CompilerMSL(const std::vector<uint32_t> &) { vk_lifetime(1); }
    CompilerMSL(const uint32_t *, size_t) { vk_lifetime(1); }
    ~CompilerMSL() { vk_lifetime(-1); }
    void check(uint32_t phase) const {
        if (entry == "second" && fixture.fail_at == phase)
            throw std::runtime_error("synthetic phase " + std::to_string(phase));
    }
    auto get_entry_points_and_stages() {
        std::vector<EntryPoint> result;
        for (auto &e : fixture.entries) result.push_back({e.name, e.model});
        return result;
    }
    void set_entry_point(const std::string &e, uint32_t model) {
        entry = e;
        record({103, model});
        check(1);
    }
    void rename_entry_point(const std::string &, const std::string &n, uint32_t) { name = n; }
    int get_active_interface_variables() { return 7; }
    void set_enabled_interface_variables(int n) { record({uint32_t(n)}); }
    void get_work_group_size_specialization_constants(SpecializationConstant &x, SpecializationConstant &, SpecializationConstant &) {
        record({104});
        check(2);
        x.id = fixture.special;
    }
    uint32_t get_execution_mode_argument(spv::ExecutionMode, uint32_t i) { return fixture.workgroup[i]; }
    ShaderResources get_shader_resources(int) { check(3); return fixture.resources; }
    const Type &get_type(uint32_t i) const { return fixture.descriptors[i].type; }
    uint32_t get_decoration(uint32_t i, spv::Decoration d) const {
        auto &r = fixture.descriptors[i];
        return d == spv::DecorationBinding ? r.binding : r.set;
    }
    Options get_msl_options() { return {}; }
    void set_msl_options(const Options &o) {
        check(4);
        record({o.platform, o.msl_version, o.dynamic_offsets_buffer_index,
            o.enable_decoration_binding, o.texture_1D_as_2D, o.texture_buffer_native, o.argument_buffers,
            uint32_t(o.argument_buffers_tier)});
    }
    void add_discrete_descriptor_set(uint32_t s) { record({100, s}); }
    void add_dynamic_buffer(uint32_t s, uint32_t b, uint32_t i) {
        record({101, s, b, i});
    }
    void add_msl_resource_binding(MSLResourceBinding b) {
        check(5);
        record({102, b.stage, b.desc_set, b.binding, b.count,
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
