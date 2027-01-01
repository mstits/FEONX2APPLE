//! Attach Rust buffer operations after the pinned GL state adapters. The
//! renderer keeps all strong references and performs command queue effects.
use anyhow::{Context, Result};

const BIND: &str = r#"_Static_assert(sizeof(buf_t) == 64 && __builtin_offsetof(buf_t, size) == 8 &&
               __builtin_offsetof(buf_t, write_use) == 24 && __builtin_offsetof(buf_t, dynamic_storage) == 40 &&
               __builtin_offsetof(buf_t, map_ptr) == 48, "GL buffer ABI");
_Static_assert(sizeof(buf_bind_t) == 16 && __builtin_offsetof(gl_state, array_buf) == 0 &&
               __builtin_offsetof(gl_state, unpack_buf) == 64 && __builtin_offsetof(gl_state, ubo) == 120 &&
               sizeof(S.ubo[0]) == 32 && NUBO == 72, "GL buffer bindings ABI");

extern buf_bind_t *feo_gl_buffer_slot(gl_state *, GLenum, buf_bind_t *);
extern buf_bind_t *feo_gl_buffer_range(gl_state *, GLuint, GLuint, GLintptr, GLsizeiptr);
extern int feo_gl_buffer_parameter(const buf_t *, GLenum, GLint *);
extern int feo_gl_buffer_usage(GLenum);
extern GLbitfield feo_gl_buffer_access(GLenum);
extern void feo_gl_buffer_unmap(buf_t *);

static buf_bind_t *buf_slot(GLenum target) {
    return feo_gl_buffer_slot(&S, target, target == GL_ELEMENT_ARRAY_BUFFER ? &cur_vao()->ebo : NULL);
}
GL(glBindBuffer, void, GLenum target, GLuint b) {
    buf_bind_t *slot = buf_slot(target);
    if (!slot) { RED1("glBindBuffer target %#x not implemented", target); return; }
    buf_t *obj = buf_of(b);
    buf_bind_set(slot, b, obj);
    if (obj) obj->created = 1;
}
static void ubo_bind(GLenum target, GLuint index, GLuint b, GLintptr off, GLsizeiptr size, const char *fn) {
    if (target != GL_UNIFORM_BUFFER) { RED1("%s target %#x not implemented", fn, target); return; }
    buf_bind_t *slot = feo_gl_buffer_range(&S, index, b, off, size);
    if (!slot) { gl_error_at(GL_INVALID_VALUE, fn); return; }
    buf_t *obj = buf_of(b);
    if (obj) obj->created = 1;
    buf_bind_set(&S.uniform_buf, b, obj);
    buf_bind_set(slot, b, obj);
}
"#;

const QUERY: &str = r#"static buf_t *bound_buf(GLenum target) {
    buf_bind_t *slot = buf_slot(target);
    return slot ? slot->obj : NULL;
}
GL(glIsBuffer, uint32_t, GLuint b) { buf_t *x = buf_of(b); return x && x->created; }
GL(glGetBufferParameteriv, void, GLenum target, GLenum p, GLint *v) {
    buf_t *b = bound_buf(target);
    if (!b) { gl_error(GL_INVALID_OPERATION); return; }
    if (!v) { gl_error(GL_INVALID_VALUE); return; }
    if (feo_gl_buffer_parameter(b, p, v)) return;
"#;

const HOST: &str = r#"static int sync_wait(id<MTLSharedEvent> event, uint64_t serial, uint64_t timeout_ns);
static uint64_t g_map_wait_ns = 10000000000ull;
enum { FEO_BUF_DATA, FEO_BUF_STORAGE, FEO_BUF_SUB_DATA, FEO_BUF_MAP, FEO_BUF_READ, FEO_BUF_WAIT };
enum { FEO_BUF_MISSING = 1, FEO_BUF_OUTSIDE, FEO_BUF_TIMEOUT };
typedef struct {
    void *contents;
    size_t capacity;
    uint64_t done, current, wait_serial;
    void *pending;
    void *(*allocate)(void *, size_t);
    int (*wait)(uint64_t, int);
} feo_buffer_host;
_Static_assert(sizeof(feo_buffer_host) == 64, "GL buffer host ABI");
extern GLenum feo_gl_buffer_run(buf_t *, feo_buffer_host *, uint32_t, GLintptr, GLsizeiptr, GLbitfield, void *);

static void *buf_allocate_shared(void *pending, size_t capacity) {
    @autoreleasepool {
        id<MTLBuffer> next = [g_dev newBufferWithLength:capacity options:MTLResourceStorageModeShared];
        void *contents = next.contents;
        if (!contents || next.length < capacity) return NULL;
        *(id<MTLBuffer> __strong *)pending = next;
        return contents;
    }
}
static int buf_wait_serial(uint64_t serial, int submit) {
    if (submit) {
        dm_gfx_enter();
        if (g_cb) cb_commit();
        dm_gfx_leave();
    }
    return sync_wait(g_ev, serial, g_map_wait_ns);
}
static int buf_run(buf_t *b, uint32_t op, GLintptr off, GLsizeiptr len, GLbitfield flags,
                   const void *data, const char *fn, GLenum tag) {
    id<MTLBuffer> next = nil;
    feo_buffer_host host = {b ? b->mb.contents : NULL, b ? b->mb.length : 0,
                            atomic_load(&g_done), g_serial, 0, &next, buf_allocate_shared, buf_wait_serial};
    GLenum e = feo_gl_buffer_run(b, &host, op, off, len, flags, (void *)data);
    switch (e) {
        case 0:
            if (next || (op == FEO_BUF_DATA && !len)) b->mb = next;
            return 1;
        case FEO_BUF_MISSING:
            if (op == FEO_BUF_MAP) RED1("%s(%#x, %ld, %ld) with no buffer storage", fn, tag, (long)off, (long)len);
            if (op == FEO_BUF_SUB_DATA) RED1("%s(%#x, %ld, %ld) with no buffer storage", fn, tag, (long)off, (long)len);
            e = GL_INVALID_OPERATION; break;
        case FEO_BUF_OUTSIDE:
            if (op == FEO_BUF_MAP) RED1("%s(%#x, %ld, %ld) outside the buffer", fn, tag, (long)off, (long)len);
            if (op == FEO_BUF_SUB_DATA) RED1("%s(%#x, %ld, %ld) outside the buffer", fn, tag, (long)off, (long)len);
            e = GL_INVALID_VALUE; break;
        case FEO_BUF_TIMEOUT:
            RED1("%s(%#x, %ld, %ld) timed out waiting for GPU serial %llu", fn, tag, (long)off, (long)len, (unsigned long long)host.wait_serial);
            e = GL_OUT_OF_MEMORY; break;
    }
    gl_error_at(e, fn);
    return 0;
}
static void buf_data(buf_t *b, GLsizeiptr size, const void *data, GLenum usage, const char *fn) {
    buf_run(b, FEO_BUF_DATA, 0, size, usage, data, fn, 0);
}
"#;

const STORAGE: &str = r#"static void buf_storage(buf_t *b, GLsizeiptr size, const void *data, GLbitfield flags, const char *fn) {
    buf_run(b, FEO_BUF_STORAGE, 0, size, flags, data, fn, 0);
}
"#;

const UPDATE: &str = r#"static int buf_wait_gpu(buf_t *b, const char *fn, GLenum target, GLintptr off, GLsizeiptr len) {
    return buf_run(b, FEO_BUF_WAIT, off, len, 0, NULL, fn, target);
}
static void buf_subdata(buf_t *b, GLintptr off, GLsizeiptr size, const void *data, const char *fn, GLenum tag) {
    buf_run(b, FEO_BUF_SUB_DATA, off, size, 0, data, fn, tag);
}
"#;

const MAP: &str = r#"static void *buf_map(buf_t *b, GLintptr off, GLsizeiptr len, GLbitfield access, const char *fn, GLenum tag) {
    return buf_run(b, FEO_BUF_MAP, off, len, access, NULL, fn, tag) ? b->map_ptr : NULL;
}
static GLbitfield map_access_bits(GLenum access, const char *fn) {
    GLbitfield bits = feo_gl_buffer_access(access);
    if (!bits) gl_error_at(GL_INVALID_ENUM, fn);
    return bits;
}
"#;

const READ: &str = r#"GL(glUnmapBuffer, uint32_t, GLenum target) {
    feo_gl_buffer_unmap(bound_buf(target));
    return 1;
}
GL(glUnmapNamedBuffer, uint32_t, GLuint name) {
    buf_t *b = buf_of(name);
    if (!b || !b->created) { gl_error(GL_INVALID_OPERATION); return 0; }
    feo_gl_buffer_unmap(b);
    return 1;
}
GLB(glGetBufferSubData, void, GLenum target, GLintptr off, GLsizeiptr size, void *data) {
    buf_run(bound_buf(target), FEO_BUF_READ, off, size, 0, data, __func__, target);
}
"#;

const SYNC: &str = r#"typedef struct { uint64_t serial; GLenum result; uint8_t commit, wait; } feo_wait_plan;
typedef uint64_t (*feo_signal_fn)(void *, int);
_Static_assert(sizeof(sync_t) == 16 && sizeof(feo_wait_plan) == 16, "GL sync ABI");
extern int feo_gl_buffer_sync_export(const sync_t *, uint64_t, uint64_t *, int *);
extern GLenum feo_gl_buffer_sync_value(const sync_t *, GLenum, GLsizei, GLsizei *, GLint *, feo_signal_fn);
extern feo_wait_plan feo_gl_buffer_sync_plan(const sync_t *, int, GLbitfield, uint64_t, uint64_t, void *, feo_signal_fn);
extern uint64_t feo_gl_buffer_wait_ms(uint64_t, uint64_t, uint64_t, int);

static const sync_t *sync_owned(const void *name) { return sync_live(name) ? name : NULL; }
static uint64_t sync_signal(void *slot, int imported) {
    id<MTLSharedEvent> event = imported ? (__bridge id<MTLSharedEvent>)mtl_nvn_event() : g_ev;
    if (slot) *(id<MTLSharedEvent> __strong *)slot = event;
    return event.signaledValue;
}
int dm_gl_sync_serial(const void *sync, uint64_t *serial, int *from_nvn) {
    gl_enter();
    int status = feo_gl_buffer_sync_export(sync_owned(sync), g_serial, serial, from_nvn);
    if (status == 2) { dm_gfx_enter(); cb_commit(); dm_gfx_leave(); }
    gl_leave();
    return status != 0;
}
static int sync_wait(id<MTLSharedEvent> event, uint64_t serial, uint64_t timeout_ns) {
    uint64_t ms = feo_gl_buffer_wait_ms(event.signaledValue, serial, timeout_ns, event != nil);
    if (ms == UINT64_MAX) return 1;
    if (!ms) return 0;
"#;

const SERVER: &str = r#"GL(glGetSynciv, void, void *sy, GLenum pname, GLsizei count, GLsizei *length, GLint *values) {
    GLenum e = feo_gl_buffer_sync_value(sync_owned(sy), pname, count, length, values, sync_signal);
    if (e) gl_error(e);
}
GLB(glWaitSync, void, void *sy, GLbitfield flags, uint64_t timeout) {
    id<MTLSharedEvent> event = nil;
    feo_wait_plan p = feo_gl_buffer_sync_plan(sync_owned(sy), 0, flags, timeout, g_serial, &event, sync_signal);
    if (p.result == 0x911d) { gl_error(GL_INVALID_VALUE); return; }
    if (!p.wait) return;
    if (g_pend_clear.bits) clears_flush();
    pass_end();
    [cb_get() encodeWaitForEvent:event value:p.serial];
}
"#;

const CLIENT: &str = r#"GLB(glClientWaitSync, GLenum, void *sy, GLbitfield flags, uint64_t timeout_ns) {
    id<MTLSharedEvent> event = nil;
    feo_wait_plan p = feo_gl_buffer_sync_plan(sync_owned(sy), 1, flags, timeout_ns, g_serial, &event, sync_signal);
    if (p.result == 0x911d) gl_error(GL_INVALID_VALUE);
    if (p.commit) { dm_gfx_enter(); cb_commit(); dm_gfx_leave(); }
    if (!p.wait) return p.result;
    gl_wait_begin();
    int ready = sync_wait(event, p.serial, timeout_ns);
    gl_wait_end();
    return ready ? GL_CONDITION_SATISFIED : GL_TIMEOUT_EXPIRED;
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        ("GL(glBindBuffer,", "GL(glBindBufferRange,", BIND),
        (
            "static buf_t *bound_buf(",
            "    RED1(\"glGetBufferParameteriv",
            QUERY,
        ),
        (
            "static int sync_wait(id<MTLSharedEvent> event, uint64_t serial, uint64_t timeout_ns);",
            "GLB(glBufferSubData,",
            UPDATE,
        ),
        ("static int buf_usage_valid(", "GLB(glBufferData,", HOST),
        (
            "if (!buf_usage_valid(",
            "usage))",
            "if (!feo_gl_buffer_usage(",
        ),
        (
            "// Immutable storage that stays mapped:",
            "GLB(glBufferStorage,",
            STORAGE,
        ),
        (
            "// The mapping is the MTLBuffer's own memory:",
            "GLB(glMapBuffer,",
            MAP,
        ),
        ("GL(glUnmapBuffer,", "GL(glFlushMappedBufferRange,", READ),
        (
            "int dm_gl_sync_serial(",
            "    for (;;) {\n        dm_teardown_check_current_thread();",
            SYNC,
        ),
        ("GL(glGetSynciv,", "// glMemoryBarrier orders", SERVER),
        ("GLB(glClientWaitSync,", "GL(glGenVertexArrays,", CLIENT),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing GL buffer anchor {start}"))?;
        let to = from
            + text[from..]
                .find(end)
                .with_context(|| format!("Missing GL buffer anchor {end}"))?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
