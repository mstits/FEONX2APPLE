//! The queue list and retained descriptor snapshots live in Rust. Preserve
//! the renderer's submission-lock and registry-lock boundaries.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// GPU bindings belong to a queue, including across submissions.",
        "// *_UI2F / *_I2F formats",
        r#"_Static_assert(sizeof S == 36336 && __builtin_offsetof(typeof(S), bst) == 32 &&
    __builtin_offsetof(typeof(S), tex_base) == 36328 && sizeof R == 624 &&
    __builtin_offsetof(typeof(R), rt.depth) == 208 && __builtin_offsetof(typeof(R), has_rt) == 240 &&
    sizeof(tex_t) == 128 && __builtin_offsetof(tex_t, serial) == 120 &&
    sizeof(treg_t) == 600 && __builtin_offsetof(treg_t, has_v) == 232 &&
    __builtin_offsetof(treg_t, evicted) == 522 && __builtin_offsetof(treg_t, used_sub) == 592 &&
    POOL_SEEN_TYPES == 10 && POOL_SEEN_WORDS == 32768, "Unexpected queue snapshot ABI");
typedef struct feo_queue feo_queue;
static feo_queue *g_active_queue, *g_queue_states;
static tex_t feo_replay_targets[9];
static void feo_queue_restore(void) { g_pso_dirty = g_dss_dirty = 1; state_restore_caches(); }
static void feo_queue_dirty(void) { PSO_DIRTY(); args_dirty_all(); }
static void feo_queue_log(const prog_t *p, int active, int inactive) {
    static unsigned n;
    if (!n++ || !(n & (n - 1))) MLOG("finalized program %p dropped from queue bindings (active queue %d, inactive queues %d; %u times so far)", (const void *)p, active, inactive, n);
}
const struct {
    typeof(S) *draw; typeof(R) *render;
    feo_queue **active, **head; tex_t *replay;
    int *skip, *relaxed, *tiled;
    void (*reset)(void), (*restore)(void), (*resolve)(void);
    const prog_t *(*combine)(const prog_t *, int);
    void (*dirty)(void), (*pipeline_dirty)(void), (*pin)(uint64_t), (*unpin)(uint64_t);
    void (*snapshot)(prog_t *, const prog_t *), (*release)(prog_t *);
    const prog_t *(*find)(uint64_t);
    void (*log)(const prog_t *, int, int);
} feo_queue_driver = {
    &S, &R, &g_active_queue, &g_queue_states, feo_replay_targets,
    &g_rc_skip, &g_last_end_relaxed, &g_fb_tiled_bar,
    state_reset, feo_queue_restore, prog_resolve, bind_stages, args_dirty_all,
    feo_queue_dirty, mtl_tex_pin, mtl_tex_unpin, mtl_prog_snapshot, mtl_prog_unpin, own_prog_find, feo_queue_log
};
extern void feo_queue_preserve_targets(void);
extern void feo_queue_preserve_programs(void);
static void rt_preserve_bound(void) { feo_queue_preserve_targets(); }
static void queue_program_preserve(void) { feo_queue_preserve_programs(); }
typedef struct {
    treg_t **table; const int *count;
    uint32_t *done, *todo, *typed;
    int (*reg)(int, const tex_t *, const view_t *);
} feo_queue_registry;
extern void feo_queue_move(const feo_queue_registry *, int, int, int, _Atomic uint32_t *);
extern void feo_queue_relocate(int, int);
void mtl_tex_pool_move(int from, int to, int n) {
    static const feo_queue_registry registry = {&g_treg, &g_ntreg, g_seen_done, g_seen_todo, &g_seen_typed[0][0], reg_tex_locked};
    os_unfair_lock_lock(&g_rmu);
    feo_queue_move(&registry, from, to, n, g_seen_buf.contents);
    os_unfair_lock_unlock(&g_rmu);
    feo_queue_relocate(from, to);
}

"#,
    )
}
