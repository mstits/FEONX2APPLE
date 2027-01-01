#!/bin/sh
# Run the pin's Metal tests directly against Rust guest functions. Only
# private ABI declarations and the pin's own assertions are compiled by Clang.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-host-metal.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
. native/checks/vk_host_common.sh
cp engine/dm/gfx/msl/clear.metal engine/dm/gfx/msl/vk_fan.metal "$work"
cat native/checks/vk_host_metal.rs "$work/modules.rs" >"$work/lib.rs"
cat >>"$work/vk_host.rs" <<'RUST'
#[unsafe(no_mangle)]
extern "C" fn test_count(which:usize)->u64{
    [&N_PASS,&N_RESUME,&N_COMPUTE,&N_DISPATCH,&N_SKIP_DISPATCH,&N_DRAW,&N_SKIP,&N_SUBMIT,&N_COPY,&ENCODER_ID][which].load(Relaxed)
}
RUST
cat >>"$work/vk_device.rs" <<'RUST'
#[unsafe(no_mangle)]
extern "C" fn test_argument_tier()->*const AtomicUsize { &ARGUMENT_TIER }
RUST
cat >>"$work/vk_device/shaders.rs" <<'RUST'
#[unsafe(no_mangle)]
unsafe extern "C" fn test_replace_library(lib:Id){
    unsafe {release(LIBRARY.swap(retain(lib),SeqCst));}
}
RUST
cat >>"$work/vk_host/queue.rs" <<'RUST'
#[unsafe(no_mangle)]
unsafe extern "C" fn test_segment(cb:Id,q:*mut Submission,fence:*mut AtomicU64,last:i32)->u64{
    unsafe {submit_segment(cb,q,fence,last!=0)}
}
#[unsafe(no_mangle)]
unsafe extern "C" fn done_advance(ticket:u64,failed:i32){
    unsafe {advance(ticket,failed!=0);}
}
RUST
cat >>"$work/vk_submit.rs" <<'RUST'
#[unsafe(no_mangle)]
unsafe extern "C" fn count_ops(cb:Command,queries:&mut u32,splits:&mut u32,ts:&mut u32,active:&mut i32,depth:i32){
    let mut capacity=Capacity{queries:*queries,splits:*splits,timestamps:*ts};
    let mut live=*active!=0;
    unsafe{capacity.count(cb,&mut live,depth as u8);}
    *queries=capacity.queries;
    *splits=capacity.splits;
    *ts=capacity.timestamps;
    *active=i32::from(live);
}
RUST
rustc "$@" --edition 2024 -Dwarnings -O -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type staticlib -Ccodegen-units=1 "$work/lib.rs" -o "$work/host.a"
{
    sed -n '/^#define VK_NO_PROTOTYPES/,/^#include <unistd.h>/p
            /^enum { K_COLOR,/,/^extern uint32_t feo_vk_conv_ob(/p
            /^typedef struct { char kind;/,/^enum { ST_VERT/p
            /^enum { MAX_VIEWPORTS/p' "$bridge"
    echo '#include <assert.h>'
    sed -n '/^@interface VkSamplerMetal/,/^@end/p' "$original"
    sed -n '/^static shinfo \*g_sh;/p; /^extern int sh_read_resources(/,/^static inline const shinfo \*sh_find(/p' "$bridge"
    sed -n '/^struct VkInstance_T /,/^struct VkSampler_T /p
            /^typedef struct vk_rt_mod /p
            /^struct VkShaderModule_T /p
            /^struct VkPipelineCache_T /,/^static int ab_init(/{ /^static int ab_init(/!p; }
            /^struct VkCommandPool_T /,/^static void \*zalloc(/{ /^static void \*zalloc(/!p; }
            /^enum { C_BRP = 1/,/^typedef struct .* c_cleara;/p
            /^enum { QW_OCC /,/^} rs_t;/p' "$bridge"
    cat <<'C'
#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); static const PFN_##name chk_##name __attribute__((unused)) = h_##name
#define VKB_RUST VK_RUST
#define VK_ALIAS(alias, target) static const PFN_##alias chk_##alias __attribute__((unused)) = h_##target
extern void *test_device(void), *test_queue(void);
extern uint64_t test_count(size_t);
extern _Atomic size_t *test_argument_tier(void);
extern VkDevice feo_vk_device(void);
extern void *feo_vk_mem_buf(VkDeviceMemory);
extern void *feo_vk_bview_tex(VkBufferView);
extern void *feo_vk_record_alloc(size_t);
extern void feo_vk_replay_ops(rs_t *, VkCommandBuffer);
extern void feo_vk_submit_replay(id<MTLCommandBuffer> __strong *, subq_t *, VkCommandBuffer);
#define replay(s,c) feo_vk_submit_replay(&(s)->cb,(s)->sq,(c))
// The queue wrapper closes all encoders before returning.
#define end_blit(s) assert((s)->be == nil)
#define dev_init() ((void)feo_vk_device())
#define g_dev ((__bridge id<MTLDevice>)test_device())
#define g_q ((__bridge id<MTLCommandQueue>)test_queue())
#define g_n_pass test_count(0)
#define g_n_resume test_count(1)
#define g_n_comp_enc test_count(2)
#define g_n_disp test_count(3)
#define g_n_skip_disp test_count(4)
#define g_n_draw test_count(5)
#define g_n_skip test_count(6)
#define g_n_submit test_count(7)
#define g_n_copy test_count(8)
#define g_enc_id test_count(9)
extern void count_ops(VkCommandBuffer,uint32_t *,uint32_t *,uint32_t *,int *,int);
extern void test_replace_library(id<MTLLibrary>);
extern uint64_t test_segment(id<MTLCommandBuffer>, subq_t *, VkFence, int);
extern void done_advance(uint64_t, int);
extern const struct { void *lock; _Atomic uint64_t *done; } feo_vk_completion;
extern uint64_t feo_vk_swap_value(void);
extern void *feo_vk_swap_event(void);
extern uint32_t feo_vk_viewports(void);
extern int feo_vk_ab_encode(abuf_t *, VkDescriptorSet, const shinfo *, uint64_t);
extern void feo_vk_bind_res(rs_t *, VkPipeline, const shinfo *, int);
#define max_viewports feo_vk_viewports
#define submit_segment test_segment
#define g_ev_val feo_vk_swap_value()
#define g_ev ((__bridge id<MTLSharedEvent>)feo_vk_swap_event())
#define g_done (*feo_vk_completion.done)
#define ab_encode feo_vk_ab_encode
#define bind_res feo_vk_bind_res
#define cb_reset(cb) h_vkResetCommandBuffer((cb),0)
#define g_ab_tier (*test_argument_tier())
#define g_rw_tex_tier g_dev.readWriteTextureSupport
#define mem_buf(m) ((__bridge id<MTLBuffer>)feo_vk_mem_buf(m))
#define bview_tex(v) ((__bridge id<MTLTexture>)feo_vk_bview_tex(v))
#define zalloc feo_vk_record_alloc
#define pipe_make(info) ({ VkPipeline result=NULL; h_vkCreateGraphicsPipelines(&g_device,NULL,1,(info),NULL,&result); result; })
#define replay_ops feo_vk_replay_ops
#define fmt_of feo_vk_fmt_of
#define fmt_has_depth feo_vk_fmt_has_depth
#define fmt_has_stencil feo_vk_fmt_has_stencil
C
    awk '/^(VKB?_RUST|VK_ALIAS)\(/{keep=1} keep{print} /;/{keep=0}' "$bridge"
    # t_vk_pass_join builds a pipeline by hand, before the API under test.
    sed -n '/^static void pipe_layout_hold(/,/^}/p; /^static uint32_t x4(/p; /^enum { HOST_TRANSFER_LIMIT /p' "$original"
} >"$work/abi.h"
export DM_MSL_DIR="$work"
for case_name in clear_int clear_attachments pass_join renderdragon conv_upload compute 1d dontcare cmds fan geom argbuf desc; do
    sed 's@^#include "../vk/hle_vk.m"@#include "abi.h"@; s/g_lib = lib;/test_replace_library(lib);/; s/g_lib = nil;/test_replace_library(nil);/' \
        "engine/dm/gfx/tests/t_vk_$case_name.m" >"$work/$case_name.m"
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Werror -Wno-deprecated-declarations \
        -Iengine/dm/gfx/vk -Iengine/dm/host -Iengine/dm/gfx/nvn -Iengine/dm/third_party/vulkan-headers/include $san \
        "$work/$case_name.m" "$work/host.a" -framework Metal -framework Foundation -Wl,-dead_strip,-u,_feo_vk_services -o "$work/$case_name"
    "$work/$case_name"
    if test "$case_name" = pass_join; then "$work/$case_name" --off; fi
done
