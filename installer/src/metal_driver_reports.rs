//! Keep the renderer's command-order generation and release/acquire handoff
//! to the completion queue. The table and all report forwarding live in Rust.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// Latest command-ordered writer of each report counter.",
        "// ---------- Occlusion queries",
        r#"typedef struct feo_reports feo_reports;
typedef struct rc_report rc_report;
typedef uint8_t (*rc_fallback_fn)(uint64_t, unsigned, uint8_t *);
static uint8_t rc_fallback(uint64_t, unsigned, uint8_t *);
extern feo_reports *feo_rc_new(const _Atomic uint64_t *, rc_fallback_fn);
extern void feo_rc_drop(feo_reports *);
extern void feo_rc_note(feo_reports *, uint64_t, int, uint64_t);
extern void feo_rc_commit(feo_reports *, uint64_t);
extern int feo_rc_value(feo_reports *, uint64_t, uint64_t *);
extern void feo_rc_write(feo_reports *, uint64_t, uint64_t, const void *, unsigned, uint64_t);
extern void feo_rc_gpu_write(feo_reports *, uint64_t, uint64_t);
extern void feo_rc_ranges(feo_reports *, const uint64_t *, const uint64_t *, int);
extern rc_report *feo_rc_find(feo_reports *, uint64_t);
extern void feo_rc_query_operand(rc_report *);
extern uint8_t feo_rc_source(feo_reports *, uint64_t, unsigned, uint8_t *, int *);
static feo_reports *g_rc_reports;
static uint64_t g_rc_change_gen = 1;
static _Atomic uint64_t g_rc_complete;
static inline __attribute__((unused)) rc_report *rc_find(uint64_t addr) { return feo_rc_find(g_rc_reports,addr); }
static inline __attribute__((unused)) void rc_query_operand(rc_report *r) { feo_rc_query_operand(r); }
static inline uint8_t rc_source(uint64_t a, unsigned n, uint8_t *out, int *unreliable) {
    return g_rc_reports ? feo_rc_source(g_rc_reports,a,n,out,unreliable) : rc_fallback(a,n,out);
}
static void rc_forget(void) {
    feo_rc_drop(g_rc_reports);
    g_rc_reports = NULL;
    g_rc_change_gen++;
}
static void rc_commit(uint64_t fence) {
    if (g_rc_reports) feo_rc_commit(g_rc_reports,fence);
}
static void rc_note_val(uint64_t addr, int kind, uint64_t val) {
    if (!g_rc_reports) g_rc_reports = feo_rc_new(&g_rc_complete,rc_fallback);
    feo_rc_note(g_rc_reports,addr,kind,val);
    g_rc_change_gen++;
}
static void rc_note(uint64_t addr, int kind) { rc_note_val(addr,kind,0); }
static int rc_value(uint64_t addr, uint64_t *v) {
    if (g_rc_reports) return feo_rc_value(g_rc_reports,addr,v);
    int unreliable=0; uint64_t tmp;
    if (rc_source(addr,8,(uint8_t *)&tmp,&unreliable)!=255) return 0;
    *v=tmp; return 1;
}
static void rc_write(uint64_t dst, uint64_t n, const void *data, unsigned period) {
    if (g_rc_reports) feo_rc_write(g_rc_reports,dst,n,data,period,0);
    g_rc_change_gen++;
}
static void rc_copy(uint64_t src, uint64_t dst, uint64_t n) {
    if (src==dst) return;
    if (g_rc_reports) feo_rc_write(g_rc_reports,dst,n,NULL,0,src);
    g_rc_change_gen++;
}
static void rc_gpu_write(uint64_t dst, uint64_t n) {
    if (g_rc_reports) feo_rc_gpu_write(g_rc_reports,dst,n);
}
static void rc_gpu_write_ranges(const uint64_t *los, const uint64_t *his, int nr) {
    if (g_rc_reports) feo_rc_ranges(g_rc_reports,los,his,nr);
}
"#,
    )?;
    // Preserve the hazard queries against the renderer's pending-write
    // and residency indexes, invoked only for bytes with no report.
    splice(
        src,
        "static uint8_t rc_source(uint64_t a, unsigned n, uint8_t *out, int *unreliable) {",
        "        int kind, page=sbw_slot(p>>12,0);",
        r#"static uint8_t rc_fallback(uint64_t a, unsigned n, uint8_t *out) {
    uint8_t known=0;
    for (unsigned b=0;b<n;b++) {
        uint64_t p=a+b;
"#,
    )?;
    splice(
        src,
        "if (g_rc_reports.n && (g_gml_rc_sub",
        " != g_sub_serial",
        "if (g_rc_reports && (g_gml_rc_sub",
    )?;
    Ok(())
}
