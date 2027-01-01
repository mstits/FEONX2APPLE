// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Mach-O section discovery and the original arm64 stub code stay native.
use anyhow::{Context, Result};

const HISTORY: &str = r#"typedef struct {
    const char *misses[512];
    _Atomic(const char *) names[4096];
    _Atomic uint8_t seen[4096];
    int asked, found, nmiss, nstub, enabled;
} feo_gl_history;
_Static_assert(sizeof(hle_ent) == 16 && sizeof(*gl_aliases) == 16 && sizeof(feo_gl_history) == 40984 &&
               __builtin_offsetof(feo_gl_history, asked) == 40960, "GL lookup ABI");
static feo_gl_history g_gl_lookup;
extern const char *feo_gl_lookup_stub(const feo_gl_history *, uint64_t);
uint64_t gl_stub_c(uint64_t k, uint64_t x0, uint64_t x1, uint64_t x2) {
    const char *name = feo_gl_lookup_stub(&g_gl_lookup, k);
    if (name) GLOG("[RED] %s called: not implemented, returns 0 (x0=%#llx x1=%#llx x2=%#llx)", name, x0, x1, x2);
    return 0;
}
"#;

const RESOLVE: &str = r#"static void gl_lookup_report(const char *name, int miss, int asked, int found, int nmiss) {
    if (miss) GLOG("[RED] eglGetProcAddress(%s): not implemented, the game gets a null pointer", name);
    else GLOG("eglGetProcAddress: %d names asked, %d implemented, %d not implemented (last %s)", asked, found, nmiss, name);
}
extern void *feo_gl_lookup(feo_gl_history *, const char *, const hle_ent *, size_t,
                           const __typeof__(*gl_aliases) *, size_t, const char *, int, __typeof__(&gl_lookup_report));
EGL(eglGetProcAddress, void *, const char *name) {
    static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
    static const hle_ent *sec;
    static unsigned long sz;
    pthread_mutex_lock(&mu);
    if (!sec) sec = (const hle_ent *)getsectiondata(DM_HOST_IMAGE, "__DATA", "swhle", &sz);
    void *fn = feo_gl_lookup(&g_gl_lookup, name, sec, sz / sizeof *sec, gl_aliases,
                            sizeof gl_aliases / sizeof *gl_aliases, gl_stubs, g_log, gl_lookup_report);
    pthread_mutex_unlock(&mu);
    return fn;
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, code) in [
        ("static void *gl_entry(", "// DM_GL_STUBS=", ""),
        ("#define NSTUB 4096", "__asm__(", HISTORY),
        ("static void *gl_stub(", "// A name the loader asks", ""),
        (
            "static const char *g_miss_name",
            "#include \"hle_gl_teardown.inc\"",
            RESOLVE,
        ),
    ] {
        let a = text
            .find(start)
            .with_context(|| format!("Missing GL lookup anchor {start}"))?;
        let b = a + text[a..]
            .find(end)
            .with_context(|| format!("Missing GL lookup anchor {end}"))?;
        text.replace_range(a..b, code);
    }
    Ok(())
}
