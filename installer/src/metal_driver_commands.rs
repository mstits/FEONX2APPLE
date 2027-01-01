//! Replay keeps ownership of its handle list and return addresses. The Rust
//! cursor borrows them only while looking ahead over canonical commands.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static int op_next(op_cursor *c,",
        "static void draw(const p_draw *dw, const p_draw_idx *di);",
        r#"typedef struct { const uint8_t *p; op_hdr h; } feo_command;
_Static_assert(sizeof(op_hdr) == 8 && __builtin_offsetof(op_hdr, size) == 4 &&
    sizeof(feo_command) == 16 && sizeof(op_cursor) == 88 &&
    __builtin_offsetof(op_cursor, ret) == 8 && __builtin_offsetof(op_cursor, ret_n) == 72 &&
    __builtin_offsetof(op_cursor, rest_i) == 76 && __builtin_offsetof(op_cursor, bad) == 80 &&
    __builtin_offsetof(op_cursor, pass_multi) == 84, "Unexpected replay cursor ABI");
_Static_assert(OP_END == 0 && OP_JUMP == 1 && OP_CALL == 3 && OP_REPORT_COUNTER == 5 &&
    OP_COPY_B2B == 6 && OP_UPDATE_UB == 7 && OP_VIEWPORTS == 11 && OP_BIND_PROGRAM == 14 &&
    OP_DRAW == 25 && OP_DRAW_IDX == 26 && OP_DISPATCH == 27 && OP_BARRIER == 28 &&
    OP_SET_TEX_POOL == 29 && OP_SET_SAMP_POOL == 30 && OP_COPY_STRIDE == 32 &&
    OP_BLEND_COLOR == 33 && OP_COPY_T2B == 34 && OP_BIND_IMG == 35 && OP_RESET_COUNTER == 37 &&
    OP_CLEAR_BUF == 39 && OP_DEPTH_CLAMP == 40 && OP_TF_BIND == 43 && OP_RAST_DISCARD == 45 &&
    OP_BIND_VBUF1 == 50 && OP_ALPHA_REF == 52 && OP_PUSH_CONST == 53 && OP_MULTI_DRAW == 55 &&
    OP_AS_BUILD == 60 && OP_AS_COPY == 61 && OP_RT_DISPATCH == 63 && OP_DEPTH_BOUNDS == 64 &&
    NVN_COUNTER_TYPE_SAMPLES_PASSED == 1, "Unexpected replay command numbers");
enum { FEO_OP_PROGRAMS = 0, FEO_OP_INDIRECT = 1, FEO_OP_WIDE = 2 };
extern feo_command feo_op_next(op_cursor *, const uint64_t *, int);
extern feo_command feo_op_select(op_cursor *, const uint64_t *, int, int *, unsigned);
extern int feo_vis_need(const uint8_t *, const uint8_t *const *, int, const uint64_t *, int);
extern int feo_dispatch_ahead(const uint8_t *, const uint8_t *const *, int, const uint64_t *, int, uint32_t);
static inline int op_next(op_cursor *c, const uint8_t **out, op_hdr *oh, const void **oa) {
    // A scalar consumer already needs the header. Keep contiguous records
    // inline and ask Rust to traverse control flow and indirect draws.
    const uint8_t *p = c->p;
    if (!p) return 0;
    uint32_t op;
    memcpy(&op, p, sizeof(op));
    if (__builtin_expect(op > OP_CALL && op != OP_MULTI_DRAW, 1)) {
        uint32_t size;
        memcpy(&size, p + sizeof(op), sizeof(size));
        c->p = p + size;
        if (oh) *oh = (op_hdr){op, size};
    } else {
        feo_command rec = feo_op_next(c, g_rest, g_nrest);
        if (!rec.p) return 0;
        p = rec.p;
        if (oh) *oh = rec.h;
    }
    if (out) *out = p;
    if (oa) *oa = p + sizeof(op_hdr);
    return 1;
}
static void vis_need_scan(const uint8_t *next) {
    g_vis_need = feo_vis_need(next, g_ret, g_ret_n, g_rest, g_nrest);
}
"#,
    )?;
    splice(
        src,
        "    op_cursor cur = {.p = g_exec_next};\n    for (int guard = 0; guard < 200000; guard++) {",
        "        const p_bind_program *bp_ = aq;",
        r#"    op_cursor cur = {.p = g_exec_next};
    for (int budget = 200000; budget > 0;) {
        feo_command rec = feo_op_select(&cur, g_rest, g_nrest, &budget, FEO_OP_PROGRAMS);
        if (!rec.p) break;
        const void *aq = rec.p + sizeof(op_hdr);
"#,
    )?;
    for (table, capacity, mode, draw) in [
        (
            "g_ixc_n",
            "IXC_MAX",
            "FEO_OP_INDIRECT",
            "p_draw dt; p_draw_idx it;",
        ),
        (
            "g_wide_n",
            "WIDE_MAX",
            "FEO_OP_WIDE",
            "p_draw_idx it; const p_draw_idx *x =",
        ),
    ] {
        splice(
            src,
            &format!(
                "        const uint8_t *q; op_hdr h; const void *a;\n        for (int guard = 0; guard < 200000 && {table} < {capacity} && op_next("
            ),
            &format!("            {draw}"),
            &format!(
                r#"        for (int budget = 200000; budget > 0 && {table} < {capacity};) {{
            feo_command rec = feo_op_select(&cur, g_rest, g_nrest, &budget, {mode});
            if (!rec.p) break;
            op_hdr h = rec.h;
            const void *a = rec.p + sizeof(op_hdr);
"#
            ),
        )?;
    }
    splice(
        src,
        "static int csh_dispatch_ahead(void) {",
        "static int cs_hoist_try(",
        r#"static int csh_dispatch_ahead(void) {
    return feo_dispatch_ahead(g_exec_next, g_ret, g_ret_n, g_rest, g_nrest, CSH_BAR);
}
"#,
    )
}
