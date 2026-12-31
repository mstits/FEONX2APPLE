// A host-only differential fixture. The pinned renderer and the adapter
// see identical VAOs, index buffers, client arrays and encoder callbacks.
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <string.h>

static void buf_release(void *object);
#include "types.inc"
static void buf_release(void *object) {
    buf_t *obj = object;
    if (obj) { assert(obj->refs > 1); obj->refs--; }
}

static struct {
    GLfloat va[16][4];
    buf_bind_t array_buf;
    GLuint restart_index;
    uint8_t restart, restart_fixed;
} S;
static vao_t vao;
static vao_t *cur_vao(void) { return &vao; }
static buf_t buffers[3], ebo;
static buf_t *buf_of(GLuint i) { return i > 0 && i < 3 ? &buffers[i] : NULL; }
static const uint64_t g_serial = 117;

typedef struct {
    uint64_t kind, primitive, count, type, offset, instances, base, start, buffered;
} Command;
typedef struct {
    size_t used;
    unsigned commands, errors, skipped, warnings, setups;
    unsigned resources[3][2];
    GLenum error;
    uint64_t use;
    Command records[192];
    vao_t array;
    float values[16][4];
    char diagnostic[256];
    uint8_t bytes[128 * 1024];
} Trace;
static Trace runs[2], *trace;
static uint8_t indices[1024], clients[8192];
static int nclients, reject, padded;

#define g_sk_attr trace->skipped
#define gl_error(code) do { trace->errors++; if (!trace->error) trace->error = (code); } while (0)
#define RED1(...) do { static int once; if (!once) { once = 1; trace->warnings++; \
    snprintf(trace->diagnostic, sizeof trace->diagnostic, __VA_ARGS__); } } while (0)

static void record(Command c) {
    assert(trace->commands < sizeof trace->records / sizeof c);
    trace->records[trace->commands++] = c;
}

@interface DrawBuffer : NSObject
@property void *contents;
@property NSUInteger length;
@end
@implementation DrawBuffer
@end
static DrawBuffer *transient;
static int fail_arena;
static id<MTLBuffer> arena_alloc(size_t n, size_t *off) {
    *off = (trace->used + 15) & ~(size_t)15;
    assert(*off + n <= sizeof trace->bytes);
    trace->used = *off + n;
    record((Command){.kind=1, .count=n, .offset=*off});
    if (fail_arena == 1) return nil;
    if (fail_arena == 2) transient.contents = NULL;
    if (fail_arena == 3) transient.length = *off + n - 1;
    if (fail_arena == 4) transient.contents = trace->bytes + 1;
    return (id<MTLBuffer>)transient;
}

@interface DrawEncoder : NSObject
@end
@implementation DrawEncoder
- (void)drawPrimitives:(MTLPrimitiveType)pt vertexStart:(NSUInteger)first
           vertexCount:(NSUInteger)n instanceCount:(NSUInteger)inst {
    record((Command){.kind=2, .primitive=pt, .count=n, .instances=inst, .start=first});
}
- (void)drawIndexedPrimitives:(MTLPrimitiveType)pt indexCount:(NSUInteger)n
                   indexType:(MTLIndexType)type indexBuffer:(id<MTLBuffer>)buf
           indexBufferOffset:(NSUInteger)off instanceCount:(NSUInteger)inst {
    assert(buf == (id<MTLBuffer>)transient);
    record((Command){.kind=3, .primitive=pt, .count=n, .type=type, .offset=off, .instances=inst});
}
- (void)drawIndexedPrimitives:(MTLPrimitiveType)pt indexCount:(NSUInteger)n
                   indexType:(MTLIndexType)type indexBuffer:(id<MTLBuffer>)buf
           indexBufferOffset:(NSUInteger)off instanceCount:(NSUInteger)inst
                  baseVertex:(NSInteger)base baseInstance:(NSUInteger)start {
    assert(buf == (id<MTLBuffer>)transient || buf == ebo.mb);
    record((Command){4, pt, n, type, off, inst, (uint64_t)base, start, buf == ebo.mb});
}
@end
static id<MTLRenderCommandEncoder> g_enc;

// Exercise the actual client-copy body with synthetic shader slots.
#define SETUP(mode, count, inst, indexed) \
    record((Command){5, mode, count, !!(indexed), 0, inst, 0, 0, 0}); \
    if (++trace->setups == (unsigned)reject) return 0; \
    id<MTLBuffer> cbuf[16] = {nil}; size_t coff[16] = {0}; \
    struct { uint16_t stride[16]; } k = {0}; \
    struct { int amap[16]; } map = {0}, *p = &map; \
    for (int s = 0; s < nclients; ++s) { \
        p->amap[s] = s; const vattr_t *a = &vao.a[s]; const vbind_t *vb = &vao.b[s]; \
        k.stride[s] = padded ? (vb->stride + 3) & ~3 : vb->stride;
#define END_SETUP \
        assert(cbuf[s] == (id<MTLBuffer>)transient); \
    } \
    return 1;

#define GLB(name, ret, ...) GL(name, ret, __VA_ARGS__)
#define GL(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#include "original.inc"
static int draw_setup(void) {
    SETUP(g_dl_mode, g_dl_n, g_dl_inst, g_dl_elems)
#include "client.inc"
    END_SETUP
}
#include "calls.inc"
#undef GL

#define GL(name, ret, ...) static ret h_##name(__VA_ARGS__)
#define draw_setup staged_setup
#define draw_arrays staged_arrays
#define draw_elements staged_elements
#define va_pointer staged_pointer
#include "staged.inc"
static int draw_setup(feo_gl_span *draw) {
    SETUP(draw->mode, draw->count, draw->instances, draw->width)
#include "transfer.inc"
    END_SETUP
}
#include "adapted.inc"

static unsigned trials, encodes, setups;
static void begin(int version) {
    trace = &runs[version];
    memset(trace, 0, __builtin_offsetof(Trace, bytes));
    memset(trace->bytes, 0xa5, sizeof trace->bytes);
    transient.contents = trace->bytes;
    transient.length = sizeof trace->bytes;
    memset(&vao, 0, sizeof vao);
    memset(&S, 0, sizeof S);
    for (int j = 0; j < 3; ++j) {
        buffers[j].created = 0;
        buffers[j].refs = 1;
    }
    ebo.use = 0;
}

static void finish(int version) {
    trace->array = vao;
    trace->use = ebo.use;
    memcpy(trace->values, S.va, sizeof S.va);
    for (int j = 0; j < 3; ++j) {
        trace->resources[j][0] = buffers[j].created;
        trace->resources[j][1] = buffers[j].refs;
    }
    if (!version) return;
    if (memcmp(&runs[0], &runs[1], sizeof(Trace))) {
        size_t i = 0;
        while (((uint8_t *)&runs[0])[i] == ((uint8_t *)&runs[1])[i]) ++i;
        fprintf(stderr, "GL draw trial %u, byte %zu, commands %u/%u, warnings %s/%s\n",
                trials, i, runs[0].commands, runs[1].commands, runs[0].diagnostic, runs[1].diagnostic);
        abort();
    }
    ++trials;
    setups += trace->setups;
    for (unsigned i = 0; i < trace->commands; i++) {
        uint64_t kind = trace->records[i].kind;
        encodes += kind >= 2 && kind <= 4;
    }
}

#define CALL(name, ...) (version ? h_##name(__VA_ARGS__) : ref_##name(__VA_ARGS__))
static void vertex(unsigned round) {
    const GLenum types[] = {GL_BYTE, GL_UNSIGNED_BYTE, GL_SHORT, GL_UNSIGNED_SHORT,
        GL_INT, GL_UNSIGNED_INT, GL_FLOAT, GL_HALF_FLOAT, GL_INT_2_10_10_10_REV, UINT32_MAX};
    GLenum type = types[round % 10];
    assert(vtype_bytes(type) == feo_gl_draw_bytes(type));
    const GLfloat v[] = { -0.0f, 0.25f, 1.0f, -3.0f };
    unsigned i = round % 19, d = round * 13 % 521;
    int size = round % 7 == 6 ? GL_BGRA : (int)(round % 7) - 1;
    int stride = round % 3 == 0 ? -1 : round % 3 == 1 ? 0 : 17;
    for (int version = 0; version < 2; ++version) {
        begin(version);
        S.array_buf.name = round % 3;
        S.array_buf.obj = buf_of(S.array_buf.name);
        vao.a[i % 16].on = 1;
        CALL(glVertexAttribBinding, i, (i + 3) % 16);
        CALL(glVertexAttribPointer, i, size, type, round*128, stride, clients + 1);
        CALL(glVertexAttribIPointer, (i + 2) % 19, size, type, stride, clients + 2);
        CALL(glVertexBindingDivisor, i, d);
        CALL(glVertexAttribFormat, (i + 3) % 19, size, type, round, 2046 + round % 4);
        CALL(glVertexAttribBinding, (i + 4) % 19, (round / 3) % 19);
        CALL(glVertexAttribDivisor, (i + 5) % 19, d);
        CALL(glBindVertexBuffer, (i + 6) % 19, round % 4, (int)(round % 5) - 1, stride);
        CALL(glVertexAttrib4f, i, 1, 2, 3, 4);
        CALL(glVertexAttrib4fv, (i + 1) % 19, v);
        finish(version);
    }
}

static void draw(unsigned round, unsigned mode, unsigned entry, GLenum type, int buffered) {
    int count = (int)(round % 129) - 1;
    int inst = round % 17 == 0 ? 0 : 1 + round % 13;
    int base = (int)(round % 11) - 3;
    int width = type == GL_UNSIGNED_INT ? 4 : type == GL_UNSIGNED_SHORT ? 2 : 1;
    size_t offset = (round / 41) % 8;
    uint32_t restart = width == 4 && round % 4 == 0 ? UINT32_MAX : 7;
    for (int i = 0; i < count; ++i) {
        uint32_t x = (i * 17u + round) % 71;
        if ((i + round) % 9 < 2 || round % 31 == 0) x = restart;
        if (width == 4 && round % 43 == 0) x = UINT32_MAX - 1;
        memcpy(indices + offset + (size_t)i * width, &x, width);
    }
    id<MTLBuffer> mb = ebo.mb;
    if (round % 37 == 0) ebo.mb = nil;
    ebo.size = round % 41 == 0 ? offset - (offset != 0) :
               round % 23 == 0 && count > 0 ? offset + (size_t)count * width - 1 : sizeof indices;
    const void *data = buffered ? (const void *)offset : round % 47 ? indices + offset : NULL;
    reject = round % 29 == 0 ? 1 : round % 11 == 0 ? 2 : 0;
    nclients = (round / 73) % 4;
    padded = !!(round & 512);
    for (int version = 0; version < 2; ++version) {
        begin(version);
        vao.ebo.obj = buffered ? &ebo : NULL;
        S.restart = (round / 3) % 2;
        S.restart_fixed = (round / 7) % 2;
        S.restart_index = restart;
        for (int s = 0; s < nclients; ++s) {
            vao.a[s].type = s == 0 ? GL_UNSIGNED_BYTE : GL_FLOAT;
            vao.a[s].size = round % 53 ? (s == 0 ? 3 : 2) : 0;
            vao.a[s].rel = 2;
            vao.b[s].stride = s == 0 ? 3 : 12;
            vao.b[s].off = (uintptr_t)(clients + s * 11);
            vao.b[s].div = s == 2 ? (round % 5) + 1 : 0;
        }
        switch (entry) {
            case 0: CALL(glDrawArrays, mode, base, count); break;
            case 1: CALL(glDrawArraysInstanced, mode, base, count, inst); break;
            case 2: CALL(glDrawElements, mode, count, type, data); break;
            case 3: CALL(glDrawRangeElements, mode, 1u, round % 8, count, type, data); break;
            case 4: CALL(glDrawRangeElementsBaseVertex, mode, 2u, round % 8, count, type, data, base); break;
            case 5: CALL(glDrawElementsBaseVertex, mode, count, type, data, base); break;
            case 6: CALL(glDrawElementsInstanced, mode, count, type, data, inst); break;
            case 7: CALL(glDrawElementsInstancedBaseVertex, mode, count, type, data, inst, base); break;
        }
        finish(version);
    }
    ebo.mb = mb;
}

// Allocation failures are adapter-only checks. The reference dereferences the
// failed allocation. No invalid destination may reach the Rust writer.
static void allocation_failures(void) {
    reject = 0;
    for (nclients = 0; nclients <= 1; ++nclients) {
        for (fail_arena = 1; fail_arena <= 4; ++fail_arena) {
            begin(1);
            trace->used = 16;
            vao.a[0].size = 1;
            vao.a[0].type = GL_FLOAT;
            vao.b[0].stride = 4;
            vao.b[0].off = (uintptr_t)clients;
            h_glDrawArrays(GL_QUADS, 0, 4);
            assert(trace->commands == 2 && trace->records[1].kind == 1);
            assert(trace->skipped == (unsigned)nclients);
            for (size_t i = 0; i < sizeof trace->bytes; i++) assert(trace->bytes[i] == 0xa5);
        }
    }
    fail_arena = 0;
    begin(1);
    h_glDrawArrays(GL_QUADS, 0, INT32_MAX);
    assert(!trace->commands && trace->warnings == 1);
}

int main(void) {
    @autoreleasepool {
        transient = [DrawBuffer new];
        DrawBuffer *indexBuffer = [DrawBuffer new];
        indexBuffer.contents = indices;
        ebo.mb = (id<MTLBuffer>)indexBuffer;
        g_enc = (id<MTLRenderCommandEncoder>)[DrawEncoder new];
        for (size_t i=0; i<sizeof clients; ++i) clients[i] = i * 37u + i / 17;
        for (unsigned i=0; i<512; ++i) vertex(i);
        const GLenum types[] = {GL_UNSIGNED_BYTE, GL_UNSIGNED_SHORT, GL_UNSIGNED_INT, 0};
        unsigned seed = 0x71903cde;
        for (unsigned i=0; i<8192; ++i) {
            seed = seed * 1664525u + 1013904223u;
            draw(seed >> 8, i % 9, (i / 9) % 8, types[(i / 72) % 4], (i / 288) % 2);
        }
        assert(setups > 5000 && encodes > 3000);
        allocation_failures();
        printf("GL draw matched %u synthetic trials, %u setups and %u encoder calls\n", trials, setups, encodes);
    }
}
