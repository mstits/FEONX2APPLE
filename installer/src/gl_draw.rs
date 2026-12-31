//! Adapt the already pinned GL unit. The encoder and all object lifetimes
//! stay with the renderer. Each restart span gets its own autorelease pool.
use anyhow::{Context, Result};

const TYPES: &str = r#"typedef struct feo_gl_request {
    const uint8_t *indices, *contents;
    size_t length;
    GLenum mode; GLint base; GLsizei count, instances;
    GLenum type; GLuint restart_index;
    uint8_t indexed, buffered, restart, fixed;
} feo_gl_request;
typedef struct {
    const uint8_t *src;
    size_t offset, allocation;
    int64_t lo, hi;
    GLenum mode; GLint base; GLuint count; GLsizei instances;
    uint32_t primitive, conversion;
    size_t width;
} feo_gl_span;
typedef struct {
    int64_t lo, hi;
    size_t len;
    const uint8_t *src;
    size_t src_stride, dst_stride, element;
} feo_gl_copy;
_Static_assert(sizeof(feo_gl_request) == 56 && sizeof(feo_gl_span) == 72 && sizeof(feo_gl_copy) == 56, "GL draw ABI");
_Static_assert(sizeof(vattr_t) == 12 && sizeof(vbind_t) == 32 && sizeof(vao_t) == 728 &&
               __builtin_offsetof(vbind_t, stride) == 16 && __builtin_offsetof(vbind_t, off) == 24 &&
               __builtin_offsetof(vao_t, b) == 192, "GL vertex ABI");
_Static_assert(MTLPrimitiveTypePoint == 0 && MTLPrimitiveTypeLine == 1 && MTLPrimitiveTypeLineStrip == 2 &&
               MTLPrimitiveTypeTriangle == 3 && MTLPrimitiveTypeTriangleStrip == 4, "Metal primitive ABI");
extern int feo_gl_draw_submit(const feo_gl_request *, void *, void (*)(void *, feo_gl_span *));
extern uint32_t feo_gl_draw_write(const feo_gl_span *, uint32_t *);
extern int feo_gl_draw_layout(feo_gl_span *, const vattr_t *, const vbind_t *, uint16_t, feo_gl_copy *);
extern void feo_gl_draw_copy(const feo_gl_copy *, uint8_t *);

static uint8_t *gl_draw_destination(id<MTLBuffer> buffer, size_t offset, size_t len) {
    uint8_t *base = buffer.contents;
    size_t capacity = buffer.length;
    if (!base || offset > capacity || len > capacity - offset || ((uintptr_t)base + offset) % 4) {
        RED1("draw: transient buffer allocation failed (%zu bytes)", len);
        return NULL;
    }
    return base + offset;
}
"#;

const CLIENT: &str = r#"        feo_gl_copy copy;
        if (!feo_gl_draw_layout(draw, a, vb, k.stride[s], &copy)) {
            g_sk_attr++;
            RED1("vertex attribute %d: client array vertices %lld..%lld (%zu bytes) out of range",
                 p->amap[s], (long long)copy.lo, (long long)copy.hi, copy.len);
            return 0;
        }
        cbuf[s] = arena_alloc(copy.len, &coff[s]);
        uint8_t *dst = gl_draw_destination(cbuf[s], coff[s], copy.len);
        if (!dst) { g_sk_attr++; return 0; }
        feo_gl_draw_copy(&copy, dst);
"#;

const ENCODE: &str = r#"static void gl_encode_span(void *buffer, feo_gl_span *draw) {
    @autoreleasepool {
        if (!draw_setup(draw)) return;
        MTLPrimitiveType pt = (MTLPrimitiveType)draw->primitive;
        if (!draw->allocation && !draw->width) {
            [g_enc drawPrimitives:pt vertexStart:draw->base vertexCount:draw->count instanceCount:draw->instances];
            return;
        }
        id<MTLBuffer> b;
        size_t off = draw->offset;
        uint32_t n = draw->count;
        MTLIndexType type = MTLIndexTypeUInt32;
        if (draw->allocation) {
            b = arena_alloc(draw->allocation, &off);
            uint8_t *dst = gl_draw_destination(b, off, draw->allocation);
            if (!dst) return;
            n = feo_gl_draw_write(draw, (uint32_t *)dst);
            if (!n) return;
        } else {
            buf_t *eb = buffer;
            eb->use = g_serial;
            b = eb->mb;
            if (draw->width == 2) type = MTLIndexTypeUInt16;
        }
        if (draw->width)
            [g_enc drawIndexedPrimitives:pt indexCount:n indexType:type indexBuffer:b indexBufferOffset:off
                           instanceCount:draw->instances baseVertex:draw->base baseInstance:0];
        else
            [g_enc drawIndexedPrimitives:pt indexCount:n indexType:type indexBuffer:b indexBufferOffset:off instanceCount:draw->instances];
    }
}
static void gl_submit(const feo_gl_request *r, buf_t *eb) {
    switch (feo_gl_draw_submit(r, eb, gl_encode_span)) {
        case 1: RED1("glDrawElements: indices outside their buffer"); break;
        case 2: RED1("glDrawElements: indices outside their buffer"); break;
        case 3: RED1("primitive mode %#x not implemented", r->mode); break;
        case 4: RED1("draw: transient allocation exceeds arena size"); break;
    }
}
static void draw_arrays(GLenum mode, GLint first, GLsizei count, GLsizei inst) {
    gl_submit(&(feo_gl_request){.mode=mode, .base=first, .count=count, .instances=inst}, NULL);
}
static void draw_elements(GLenum mode, GLsizei count, GLenum type, const void *indices, GLint base, GLsizei inst) {
    if (count <= 0 || inst <= 0) return;
    buf_t *eb = cur_vao()->ebo.obj;
    gl_submit(&(feo_gl_request){indices, eb ? eb->mb.contents : NULL, eb ? eb->size : 0,
                                mode, base, count, inst, type, S.restart_index,
                                1, eb != NULL, S.restart, S.restart_fixed}, eb);
}
"#;

const VERTEX: &str = r#"extern void feo_gl_draw_format(vattr_t *, GLint, GLenum, uint32_t, GLuint);
extern int feo_gl_draw_pointer(vao_t *, GLuint, GLint, GLenum, uint32_t, GLsizei, const void *, GLuint);
extern int feo_gl_draw_divisor(vao_t *, GLuint, GLuint, int);
extern int feo_gl_draw_binding(vao_t *, GLuint, GLuint);
extern int feo_gl_draw_buffer(vao_t *, GLuint, GLintptr, GLsizei);
#define va_format feo_gl_draw_format
static void va_pointer(GLuint i, GLint size, GLenum type, uint32_t norm, GLsizei stride, const void *ptr) {
    vao_t *v = cur_vao();
    if (!feo_gl_draw_pointer(v, i, size, type, norm, stride, ptr, S.array_buf.name)) { gl_error(GL_INVALID_VALUE); return; }
    buf_bind_set(&v->b[i].buf, S.array_buf.name, S.array_buf.obj);
}
"#;

const BINDINGS: &str = r#"    if (!feo_gl_draw_binding(cur_vao(), i, bi)) gl_error(GL_INVALID_VALUE);
}
GL(glBindVertexBuffer, void, GLuint bi, GLuint buf, GLintptr off, GLsizei stride) {
    vao_t *v = cur_vao();
    if (!feo_gl_draw_buffer(v, bi, off, stride)) { gl_error(GL_INVALID_VALUE); return; }
    buf_t *obj = buf_of(buf);
    if (obj) obj->created = 1;
    buf_bind_set(&v->b[bi].buf, buf, obj);
}
GL(glVertexBindingDivisor, void, GLuint bi, GLuint d) {
    if (!feo_gl_draw_divisor(cur_vao(), bi, d, 0)) gl_error(GL_INVALID_VALUE);
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "static int vtype_bytes(",
            "// What a draw's pipeline",
            "extern int feo_gl_draw_bytes(GLenum);\n#define vtype_bytes feo_gl_draw_bytes\n",
        ),
        ("static int g_dl_mode,", "// Everything a draw needs", TYPES),
        (
            "static int draw_setup(void)",
            " {",
            "static int draw_setup(feo_gl_span *draw)",
        ),
        (
            "        // Client memory: GL lets",
            "    }\n    for (int i = 0; i < NGL_COLORS;",
            CLIENT,
        ),
        (
            "(unsigned)g_dl_mode,",
            ");",
            "draw->mode, draw->width ? \"indexed\" : \"array\", (int)draw->count, draw->instances",
        ),
        (
            "static MTLPrimitiveType prim_of(",
            "GLB(glDrawArrays,",
            ENCODE,
        ),
        (
            "static void va_format(",
            "GL(glVertexAttribPointer,",
            VERTEX,
        ),
        (
            "    if (i >= 16) { gl_error(GL_INVALID_VALUE); return; }\n    vao_t *v = cur_vao(); v->a[i].bind",
            "}\nGL(glVertexAttribFormat,",
            "    if (!feo_gl_draw_divisor(cur_vao(), i, d, 1)) gl_error(GL_INVALID_VALUE);\n",
        ),
        (
            "    if (i >= 16 || bi >= 16)",
            "GL(glVertexAttrib4f,",
            BINDINGS,
        ),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing GL draw anchor {start}"))?;
        let to = from
            + text[from..]
                .find(end)
                .with_context(|| format!("Missing GL draw anchor {end}"))?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
