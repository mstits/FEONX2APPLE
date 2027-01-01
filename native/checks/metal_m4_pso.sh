#!/bin/sh
# Exercise the real host's pending-build races with the pin's GateDevice,
# and compare descriptors against the original functions in one process.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m4_pso.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
gfx=engine/dm/gfx
tests="$work/dm/gfx/tests"
host="$work/dm/host"
mkdir -p "$tests" "$host/gen/msl-macosx"
cp -R "$gfx/nvn" "$gfx/tex" "$gfx/msl_mount.h" "$work/dm/gfx/"
cp engine/dm/host/*.h engine/dm/host/game_profile.c engine/dm/host/crash.c engine/dm/host/hle_bigstack.c "$host/"
cp "$gfx/tests/Makefile" "$gfx/tests/t_host_stubs.c" "$tests/"
# Use just this adapter with the original host. The fixture deliberately
# includes the renderer so it can install simultaneous waiters in its maps.
rustc --edition 2024 -Dwarnings native/checks/metal_m4_pso.rs -o "$work/adapter"
"$work/adapter" "$gfx/nvn/nvn_mtl.m" > "$work/dm/gfx/nvn/nvn_mtl.m"
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"fixture", c"", b"")];' > "$FEO_MSL_TABLE"
rustc --edition 2024 --cfg feo_host_msl --crate-type staticlib -Dwarnings -Cpanic=abort \
    -Ctarget-cpu="$cpu" -Copt-level=1 native/checks/metal_m4_pso.rs -o "$work/render.a"
{
    # Metal validates protocol conformance before handing test functions
    # to GateDevice. The pin's double provides the queried functionType.
    sed -e 's/^int main(void)/static int run_pending(void)/' \
        -e 's/^@interface TestFunction : NSObject$/& <MTLFunction>/' "$gfx/tests/t_pso_pending.m"
    sed -n '/^static const char \*const g_pw_why\[/p' "$gfx/nvn/nvn_mtl.m"
    # Keep calls between reference functions on the reference side.
    awk '
        /^(static |void mtl_pso_line)/ && /\{([[:space:]]*\/\/.*)?$/ &&
        / (pso_col4|pbase_key_of_sb|pso_desc_formats_valid|pso_key_fill|pso_off|sb_mask_for|sb_checked_need3|cps_off|cps_sb_mask|pso_early_read_only|mtl_pso_line|\*pso_fout_hint)\(/ {emit=1}
        emit { sub(/^static (inline )?/, ""); print }
        /^}/ {emit=0}
    ' "$gfx/nvn/nvn_mtl.m" | sed -E 's/(pso_col4|pbase_key_of_sb|pso_desc_formats_valid|pso_key_fill|pso_off|sb_mask_for|sb_checked_need3|cps_off|cps_sb_mask|pso_early_read_only|mtl_pso_line|pso_fout_hint)\(/ref_\1(/g'
    echo '#define EXPECT(label, a, b) EXPECT_EQ(label, a, b)'
    echo '#define failed g_failed'
    sed -n '/^static __weak MTL4RenderPipelineDescriptor \*g_spec_made;/,/^}/ { s/call < 2/call < 256/; p; }' "$gfx/tests/t_pso_archive.m"
    echo '#undef failed'
    cat <<'OBJC'
void feo_test_set(unsigned w, uint64_t seed, NvShader *vs, NvShader *fs, MTLRenderPipelineDescriptor *d) {
    state_reset();
    d.vertexFunction = vs->fn;
    d.fragmentFunction = (w & 1) ? fs->fn : nil;
    vs->depth_zero = w & 1;
    fs->has_bz = !!(w & 2);
    fs->rf.color_known = !!(w & 4);
    fs->rf.color_mask = seed;
    vs->rf.sblen_fits = !!(w & 8); fs->rf.sblen_fits = !!(w & 16);
    vs->sb_live = seed; fs->sb_live = seed >> 32;
    fs->early_read_only = !!(w & 32); fs->rf.tex_pool = !!(w & 64);
    g_pso_pred = !!(w & 128); g_pso_bc = (w >> 7) & 3; g_pso_icb = w & 1;
    g_gmem_need_radix = !!(w & 256);
    S.chmask.mask = seed; S.color.blend_en = seed >> 32;
    S.ms.a2c = w & 1; S.ds.dt = 1; S.ds.dw = 0;
    for (int i = 0; i < 8; ++i) {
        S.blend[i].src_rgb = 1 + ((seed >> (4*i)) & 7);
        S.blend[i].dst_rgb = 1 + ((seed >> (4*i+3)) & 7);
        S.blend[i].eq_rgb = 1;
    }
    g_pp_kicked += 7; g_pp_done_n += 3; g_pp_stolen += 2;
    g_pw_n[w%5]++; g_pw_ns[w%5] += seed % 100000000;
    g_pt_hit_n += w; g_pt_hit_ns += seed % 100000000;
    g_arch_hit_comp_n += w & 1; g_arch_hit_comp_ns += seed % 100000;
    g_cps_arch += w & 1; g_cps_run++; g_cps_build_ns += seed % 100000;
    g_bc_draws += w & 1;
}
extern void feo_test_matrix(NvShader *, NvShader *);
int main(void) {
    if (run_pending()) return 1;
    @autoreleasepool {
        spec_desc_ownership();
        feo_test_matrix(fixture_shader("0123456789abcdef-v", MTLFunctionTypeVertex),
                        fixture_shader("fedcba9876543210-f", MTLFunctionTypeFragment));
    }
    return !!g_failed;
}
OBJC
} > "$tests/t_pso_pending.m"
cd "$tests"
# The tests use synthetic functions. No metallib, GPU or device is needed.
sources=$(find ../nvn ../tex -depth 1 \( -name '*.c' -o -name '*.m' -o -name '*.S' \) \
    ! -name hle_nvn.c ! -name host_msl.m | tr '\n' ' ')
if ! make -s -j1 -f Makefile -f - -o ../../host/gen/msl-macosx/host_msl_gen.h OPT=-O0 \
    DEBUG="-mcpu=$cpu" OBJ_DIR=build/obj "GFX=$sources" t_pso_pending > "$work/build.log" 2>&1 <<'MAKE'
FW += ../../../render.a -Wl,-dead_strip -framework CoreFoundation
MAKE
then
    tail -40 "$work/build.log" >&2
    exit 1
fi
HOME="$work" ./t_pso_pending > "$work/test.log" 2>&1 || { tail -40 "$work/test.log" >&2; exit 1; }
grep '^== .*pending checks' "$work/test.log"
echo 'Metal 4 matched 512 descriptor, key, specialization, hint and timing cases plus 512 ownership probes'
