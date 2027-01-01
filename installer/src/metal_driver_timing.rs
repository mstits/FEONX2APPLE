//! Keep Metal's timestamp-heap reads and conversion of a counter sample in
//! the renderer. Rust publishes feedback, merges concurrent GPU intervals,
//! and places reports on the submission timeline.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static uint64_t gpu_s_guest_ns_at(",
        "static uint64_t gpu_s_guest_ns(double",
        r#"_Static_assert(SEG_CLK_N == 1024 && sizeof(seg_clk) == 20512 &&
    offsetof(seg_clk, cm) == 18450, "Unexpected segment clock ABI");
extern uint64_t gpu_s_guest_ns_at(double, uint64_t);
extern uint64_t feo_gpu_report(const seg_clk *, int (*)(void), uint32_t, uint32_t, int,
    uint64_t, uint64_t, uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "static uint64_t seg_idle_before(",
        "static uint64_t rep_ticks(",
        "",
    )?;
    splice(
        src,
        "        if (ns && sc->begin && ns + 500000",
        "    return ns ? nvn_timestamp_from_ns(ns) : gpu_ticks();",
        r#"    }
    ns = feo_gpu_report(sc, ts_mode, o->seg, last, top, ns, c0, c1, off);
"#,
    )?;
    splice(
        src,
        "static struct {\n    _Atomic uint64_t frame, ns, t0, t1, c0;",
        "static _Atomic uint64_t g_cur_frame;",
        r#"typedef struct {
    _Atomic uint64_t frame, ns, t0, t1, c0;
    _Atomic uint64_t iv[GPU_IV_MAX][2];
    _Atomic uint32_t ni;
    _Atomic int pending;
} feo_gpu_frame;
_Static_assert(GRING == 1024 && GPU_IV_MAX == 32 && sizeof(feo_gpu_frame) == 560 &&
    offsetof(feo_gpu_frame, pending) == 556, "Unexpected GPU feedback ABI");
feo_gpu_frame feo_gpu_frames[GRING];
#define g_gpu feo_gpu_frames
"#,
    )?;
    splice(
        src,
        "static void gpu_tag_begin(uint64_t f) {",
        "static void gpu_tag_f(id<MTLCommandBuffer>",
        r#"extern void gpu_tag_begin(uint64_t);
extern void gpu_tag_done(uint64_t, double, double);
extern int gpu_time_valid(double, double);
extern void feo_gpu_commit(uint64_t, uint64_t);
static void gpu_tag_commit(DmCommitFB *fb, uint64_t t) {
    if (fb) feo_gpu_commit(fb->gpu_tag, t);
}
"#,
    )?;
    splice(
        src,
        "double mtl_gpu_ms(uint64_t f) {",
        "static void rp_flush_at(const char *fn, int line);",
        r#"extern double mtl_gpu_ms(uint64_t);
extern int mtl_gpu_span(uint64_t, uint64_t *, uint64_t *);
extern double mtl_gpu_queue_ms(uint64_t);
extern int mtl_gpu_done(uint64_t, uint64_t *);
"#,
    )?;
    splice(
        src,
        "static uint64_t g_line_fence, g_line_end;",
        "// Publish a 16-byte NVNcounterData",
        r#"typedef struct { uint64_t fence, end; } feo_gpu_line;
static feo_gpu_line g_line;
#define g_line_fence g_line.fence
#define g_line_end g_line.end
extern uint64_t feo_gpu_place(feo_gpu_line *, const seg_clk *, int, uint64_t, uint64_t, uint64_t, uint64_t);
static uint64_t sub_place(const post_rec *r, uint64_t c0, uint64_t c1) {
    uint64_t fence = atomic_load(&r->fence);
    return feo_gpu_place(&g_line, r->sc, ts_mode(), fence, r->t_ready, c0, c1);
}
"#,
    )
}
