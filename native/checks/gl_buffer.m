// Exercise the pinned GL handlers with memory-backed Metal objects. Both
// binaries write identical ordered traces, excluding process-local pointers.
#import <Metal/Metal.h>
#include <assert.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }
#include "types.inc"
typedef struct { buf_t *buffer; } tex_t;
typedef struct {
    buf_bind_t array_buf, uniform_buf, texture_buf, pack_buf, unpack_buf, rb;
    GLuint fb, read_fb, prog, vao;
    int unit;
    struct { buf_bind_t buf; GLintptr off; GLsizeiptr size; } ubo[NUBO];
    struct { struct { tex_t *obj; } tbuf; } units[NUNITS];
} gl_state;
static gl_state S;
static vao_t vertex;
#ifdef ADAPTED
NAMES(vao_t, g_vaos, g_nvaos, g_capvaos)
#define g_vao0 vertex
#else
static vao_t *cur_vao(void) { return &vertex; }
#endif
static void texture_buffer_attach(tex_t *t, buf_t *obj) {
    if (obj) ++obj->refs;
    buf_release(t->buffer);
    t->buffer = obj;
}

static int trace = 1;
static GLenum error;
static unsigned waits, commits, allocations, timeouts, failures;
static int fail_alloc, fail_wait, g_cb, depth;
static uint64_t g_serial;
static _Atomic uint64_t g_done;
static id<MTLSharedEvent> g_ev;
#define LOG(...) do { if (trace) printf(__VA_ARGS__); } while (0)
#define RED1(...) do { static int once; if (!once) { once = 1; LOG(__VA_ARGS__); } } while (0)
#define gl_error(e) gl_error_at(e, __func__)
static void gl_error_at(GLenum e, const char *fn) {
    if (!error) error = e;
    LOG("error %s %u\n", fn, e);
}
static void dm_gfx_enter(void) { assert(!depth); ++depth; LOG("enter\n"); }
static void dm_gfx_leave(void) { assert(depth == 1); --depth; LOG("leave\n"); }
static void cb_commit(void) {
    assert(depth);
    ++commits;
    LOG("commit %llu\n", (unsigned long long)g_serial);
    ++g_serial;
    g_cb = 0;
}
#define sync_wait buffer_fixture_wait
static int sync_wait(id<MTLSharedEvent> event, uint64_t serial, uint64_t timeout_ns) {
    assert(!depth && event == g_ev && timeout_ns == 10000000000ull);
    ++waits;
    timeouts += fail_wait;
    LOG("wait %llu %d\n", (unsigned long long)serial, fail_wait);
    if (!fail_wait && serial > g_done) g_done = serial;
    return !fail_wait;
}

@interface HostBuffer : NSObject
@property void *contents;
@property NSUInteger length;
@property unsigned generation;
@end
@implementation HostBuffer
- (void)dealloc { free(_contents); }
@end
@interface HostDevice : NSObject
@end
@implementation HostDevice
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)options {
    assert(options == MTLResourceStorageModeShared && n && n % 16 == 0 && n <= 8192);
    LOG("allocation %zu %d\n", (size_t)n, fail_alloc);
    ++allocations;
    if (fail_alloc) ++failures;
    if (fail_alloc == 1) return nil;
    HostBuffer *buffer = [HostBuffer new];
    buffer.generation = allocations;
    buffer.length = n - (fail_alloc == 2);
    if (fail_alloc != 3) {
        buffer.contents = malloc(n);
        assert(buffer.contents);
        memset(buffer.contents, 0xa5, n);
    }
    return (id<MTLBuffer>)buffer;
}
@end
static HostDevice *g_dev;
#define GL(name, ret, ...) static ret h_##name(__VA_ARGS__)
#define GLB(name, ret, ...) GL(name, ret, __VA_ARGS__)
#include "calls.inc"
#undef sync_wait

// The sync fixture uses the actual polling loop, including teardown checks,
// with synthetic native and imported events. No wall clock time elapses.
static int g_q, gl_depth, parking, released;
static unsigned polls, checks, encoded, wait_started;
static struct { unsigned bits; } g_pend_clear;
static void *delete_during_wait;
static void h_glDeleteSync(void *s);
static void gl_enter(void) { assert(!gl_depth); ++gl_depth; }
static void gl_leave(void) { assert(gl_depth); --gl_depth; }
static void gl_wait_begin(void) {
    assert(!released);
    released = 1;
    ++wait_started;
    LOG("release\n");
    if (delete_during_wait) {
        h_glDeleteSync(delete_during_wait);
        delete_during_wait = NULL;
    }
}
static void gl_wait_end(void) { assert(released); released = 0; LOG("resume\n"); }
static void dm_teardown_check_current_thread(void) { ++checks; }
static int dm_teardown_is_parking(void) { return parking; }
static void clears_flush(void) { assert(g_pend_clear.bits); g_pend_clear.bits = 0; LOG("clear\n"); }
static void pass_end(void) { LOG("end\n"); }

@interface HostEvent : NSObject
@property uint64_t signaledValue;
@property unsigned completeAt;
@property unsigned steps;
@end
@implementation HostEvent
- (BOOL)waitUntilSignaledValue:(uint64_t)value timeoutMS:(uint64_t)step {
    assert(step > 0 && step <= 10);
    LOG("poll %llu %llu\n", (unsigned long long)value, (unsigned long long)step);
    ++polls;
    if (++_steps != _completeAt) return NO;
    _signaledValue = value;
    return YES;
}
@end
static HostEvent *imported;
static void *mtl_nvn_event(void) { LOG("import\n"); return (__bridge void *)imported; }

@interface HostCommand : NSObject
@end
@implementation HostCommand
- (void)encodeWaitForEvent:(id<MTLEvent>)event value:(uint64_t)value {
    assert(event == (id<MTLEvent>)imported);
    ++encoded;
    LOG("dependency %llu\n", (unsigned long long)value);
}
@end
static HostCommand *command;
static id<MTLCommandBuffer> cb_get(void) { g_cb = 1; LOG("queue\n"); return (id<MTLCommandBuffer>)command; }
#include "sync.inc"

static void fence_trial(unsigned k) {
    const uint64_t budgets[] = {0, 1, 999999, 1000000, 10999999, 11000000, 20000000, 25000000, UINT64_MAX};
    uint64_t ns = budgets[k % (sizeof budgets / sizeof *budgets)];
    HostEvent *local = [HostEvent new];
    imported = [HostEvent new];
    local.signaledValue = (k / 7) % 11;
    imported.signaledValue = (k / 5) % 12;
    local.completeAt = imported.completeAt = ns == UINT64_MAX ? 2 : (k / 9) % 5;
    g_serial = 8;
    g_ev = (id<MTLSharedEvent>)local;
    assert(dm_gl_event() == (__bridge void *)local);
    g_cb = 1;
    g_q = k & 1;
    parking = k % 3 == 0;
    error = 0;
    g_pend_clear.bits = (k / 3) & 1;
    int cross = k % 3 == 1;
    uint64_t serial = 5 + ((k / 2) % 6);
    void *fence = k % 3 == 0 ? h_glFenceSync(GL_SYNC_GPU_COMMANDS_COMPLETE, 0) :
                              dm_gl_sync_publish(serial, cross);
    assert(fence && h_glIsSync(fence) && !h_glIsSync(NULL));
    uint64_t unknown = k;
    void *name = k % 17 == 0 ? NULL : k % 19 == 0 ? &unknown : fence;
    LOG("sync %u %u\n", k, h_glIsSync(name));
    for (GLenum p = GL_OBJECT_TYPE; p <= GL_SYNC_FENCE; ++p) {
        GLsizei count = (int)((k / 4) % 4) - 1;
        GLsizei length = -8;
        GLint values[2] = {-77, -44};
        h_glGetSynciv(name, p, count, k & 2 ? NULL : &length, values);
        LOG("query %u %d %d %d %d\n", p, count, length, values[0], values[1]);
    }
    g_pend_clear.bits = k & 1;
    h_glWaitSync(name, k % 13 == 0 ? 1 : 0, k % 11 == 0 ? 0 : UINT64_MAX);
    h_glMemoryBarrier(k);
    GLbitfield flags = (k / 13) % 4;
    GLenum result = h_glClientWaitSync(name, flags, ns);
    LOG("client %u %u\n", result, error);
    uint64_t found = 0x1234;
    int other = 3;
    int valid = dm_gl_sync_serial(name, &found, &other);
    LOG("export %d %llu %d\n", valid, (unsigned long long)found, other);
    int waited = dm_gl_wait_serial(serial, ns == UINT64_MAX ? 23000000 : ns);
    LOG("serial %d %u %u %u\n", waited, checks, polls, encoded);
    h_glDeleteSync(fence);
    assert(!h_glIsSync(fence));
    h_glDeleteSync(NULL);
    h_glDeleteSync(&unknown);
    assert(!released && !gl_depth && !depth);
}

static void fences(void) {
    command = [HostCommand new];
    assert(!dm_gl_sync_publish(42, 0));
    assert(dm_gl_wait_serial(0, 0) && !dm_gl_wait_serial(1, 500));
    for (unsigned k = 0; k < 1024; ++k) {
        @autoreleasepool { fence_trial(k); }
    }
    assert(checks > 200 && polls > 200 && encoded > 30 && wait_started > 200);
    // The host drops its GL lock while waiting. A released fence must not
    // be consulted again by the waiting thread.
    imported.signaledValue = 0;
    imported.steps = 0;
    imported.completeAt = 2;
    delete_during_wait = dm_gl_sync_publish(77, 1);
    assert(h_glClientWaitSync(delete_during_wait, 0, 30000000) == GL_CONDITION_SATISFIED);
    assert(!delete_during_wait);
    assert(!CFSetGetCount(g_syncs));
    CFSetApplyFunction(g_syncs, sync_free, NULL);
    CFRelease(g_syncs);
    g_syncs = NULL;
    g_ev = nil;
}


static uint8_t source[8192], output[257];
static intptr_t address(buf_t *b, const void *p) {
    if (!p) return -1;
    uintptr_t begin = (uintptr_t)b->mb.contents, at = (uintptr_t)p;
    assert(at >= begin && at - begin < b->size);
    return (intptr_t)(at - begin);
}
static void state(buf_t *b) {
    HostBuffer *mb = (HostBuffer *)b->mb;
    assert((size_t)mb.length >= b->size);
    LOG("buffer %u %u %u %d %u %u %ld %zu %lu %llu %llu %u %u\n",
        b->refs, b->created, b->usage, b->immutable, b->dynamic_storage, b->mapped,
        (long)address(b, b->map_ptr), b->size, (unsigned long)mb.length,
        (unsigned long long)b->use, (unsigned long long)b->write_use, mb.generation, error);
    if (mb.length) assert(fwrite(mb.contents, 1, mb.length, stdout) == mb.length);
    error = 0;
}
static void query(GLenum target, buf_t *b) {
    GLenum params[] = {0x8764, 0x8765, 0x88bc, 0x821f, UINT32_MAX};
    for (size_t i=0; i<sizeof params / sizeof *params; ++i) {
        GLint v = -123;
        h_glGetBufferParameteriv(target, params[i], &v);
        LOG("%d ", v);
    }
    void *p = NULL;
    h_glGetBufferPointerv(target, 0x88bd, &p);
    LOG("map %ld\n", (long)address(b, p));
    h_glGetBufferPointerv(target, 0, &p);
    state(b);
}

static uint32_t seed = 0x52c914e3;
static uint32_t next(void) { seed = seed * 1664525u + 1013904223u; return seed >> 8; }
static void pending(buf_t *b) {
    g_serial = 9;
    g_done = 4;
    b->use = next() % 11;
    b->write_use = next() % 11;
    g_cb = next() & 1;
    fail_wait = next() % 7 == 0;
}
static void trial(unsigned k) {
    GLenum targets[] = {GL_ARRAY_BUFFER, GL_ELEMENT_ARRAY_BUFFER, GL_UNIFORM_BUFFER,
                        GL_TEXTURE_BUFFER, GL_PIXEL_PACK_BUFFER, GL_PIXEL_UNPACK_BUFFER};
    GLenum target = targets[k % 6];
    memset(&S, 0, sizeof S);
    memset(&vertex, 0, sizeof vertex);
    error = 0;
    fail_alloc = 0;
    LOG("trial %u\n", k);
    GLuint names[3];
    h_glGenBuffers(2, names);
    h_glCreateBuffers(1, names+2);
    h_glCreateBuffers(-1, NULL);
    GLuint name = names[0], unused = names[1];
    buf_t *b = buf_of(name);
    assert(b && !h_glIsBuffer(name) && h_glIsBuffer(names[2]));
    // DSA rejects names that have only been reserved. Invalid access has
    // priority over a missing name for whole-buffer maps.
    h_glNamedBufferData(unused, 8, source, 0x88e4);
    h_glNamedBufferStorage(unused, 8, source, 0);
    h_glNamedBufferSubData(unused, 0, 8, source);
    assert(!h_glMapNamedBuffer(unused, 0) && !h_glMapNamedBuffer(unused, GL_READ_ONLY));
    assert(!h_glMapNamedBufferRange(unused, 0, 8, GL_MAP_READ_BIT));
    assert(!h_glUnmapNamedBuffer(unused));
    h_glFlushMappedNamedBufferRange(unused, 0, 8);
    h_glBindBuffer(0, unused);
    h_glBufferData(target, 3, NULL, 0);
    h_glBufferStorage(target, 0, NULL, 0);
    h_glBufferSubData(target, 0, 0, source);
    assert(!h_glMapBufferRange(target, 0, 1, GL_MAP_WRITE_BIT));
    h_glGetBufferSubData(target, 0, 0, output);
    assert(h_glUnmapBuffer(target));
    query(target, b);
    unsigned point = k % (NUBO + 1);
    h_glBindBufferBase(0, point, name);
    h_glBindBufferRange(GL_UNIFORM_BUFFER, point, name, (int)(k % 9)-1, (int)(k % 17)-1);
    if (point < NUBO) LOG("ubo %u %ld %ld\n", S.ubo[point].buf.name, (long)S.ubo[point].off, (long)S.ubo[point].size);
    h_glBindBufferBase(GL_UNIFORM_BUFFER, point, k & 1 ? name : 0);
    h_glBindBuffer(target, name);
    assert(h_glIsBuffer(name) && bound_buf(target) == b);
    h_glBindBuffer(target, name);
    query(target, b);

    // Reuse idle storage, grow, shrink, orphan, discard, and become immutable.
    int initial = k % 29 == 0 ? 4608 : (int)(next() % 160 + 16);
    h_glBufferData(target, initial, source + 1, 0x88e4);
    pending(b);
    state(b);
    int size = k % 37 == 0 ? -1 : k % 19 == 0 ? 0 : (int)(next() % 159 + 1);
    const void *data = next() % 3 ? source + 3 : NULL;
    GLenum usage = 0x88df + (next() % 14);
    GLbitfield flags = next() & 0x1ff;
    fail_alloc = k % 31 == 0;
    switch (next() % 4) {
        case 0: h_glBufferData(target, size, data, usage); break;
        case 1: h_glNamedBufferData(name, size, data, usage); break;
        case 2: h_glBufferStorage(target, size, data, flags); break;
        default: h_glNamedBufferStorage(name, size, data, flags); break;
    }
    fail_alloc = 0;
    if (b->immutable) {
        h_glBufferData(target, size, source, usage);
        h_glNamedBufferStorage(name, size, source, flags);
    }
    query(target, b);

    GLintptr off = (int)(next() % 18) - 1;
    GLsizeiptr len = (int)(next() % 47) - 1;
    if (k % 31 == 0) off = INTPTR_MAX;
    if (k % 41 == 0) { off = (GLintptr)b->size; len = 0; }
    pending(b);
    // Force full, prefix and suffix updates while earlier draws still read
    // the store. Verify untouched bytes and rounded allocation padding.
    if (!b->immutable && b->size && b->size <= sizeof output - 2 && k % 13 < 3) {
        b->use = g_serial;
        b->write_use = 0;
        off = k % 13 == 2 ? (GLintptr)(b->size / 3) : 0;
        len = k % 13 == 1 ? (GLsizeiptr)(b->size / 2) : (GLsizeiptr)b->size - off;
    }
    if (k & 1) h_glBufferSubData(target, off, len, source + 5);
    else h_glNamedBufferSubData(name, off, len, source + 5);
    state(b);

    pending(b);
    GLbitfield bits = k % 128;
    GLenum access = GL_READ_ONLY + next() % 4;
    void *mapped;
    switch (next() % 4) {
        case 0: mapped = h_glMapBuffer(target, access); break;
        case 1: mapped = h_glMapNamedBuffer(name, access); break;
        case 2: mapped = h_glMapBufferRange(target, off, len, bits); break;
        default: mapped = h_glMapNamedBufferRange(name, off, len, bits); break;
    }
    LOG("result %ld\n", (long)address(b, mapped));
    if (mapped) *(uint8_t *)mapped = k;
    query(target, b);
    h_glFlushMappedBufferRange(target, off, len);
    h_glFlushMappedNamedBufferRange(name, off, len);
    assert(k & 1 ? h_glUnmapBuffer(target) : h_glUnmapNamedBuffer(name));
    state(b);

    pending(b);
    memset(output, 0x67, sizeof output);
    h_glGetBufferSubData(target, off, len, output + 1);
    assert(fwrite(output, 1, sizeof output, stdout) == sizeof output);
    state(b);
    if (k % 4 == 0) {
        pending(b);
        int ready = buf_wait_gpu(b, "texture upload", GL_PIXEL_UNPACK_BUFFER, 0, 16);
        LOG("upload %d\n", ready);
        state(b);
    }
    // The current bindings must be detached while another VAO still owns it.
    tex_t texture = {0};
    S.units[17].tbuf.obj = &texture;
    texture_buffer_attach(&texture, b);
    buf_bind_set(&vertex.b[7].buf, name, b);
    buf_bind_t retained = {0};
    buf_bind_set(&retained, name, b);
    h_glDeleteBuffers(3, names);
    S.units[17].tbuf.obj = NULL;
    assert(!texture.buffer && !vertex.b[7].buf.obj && !buf_of(name) && b->refs == 1);
    assert(!bound_buf(target) && !S.uniform_buf.obj);
    if (point < NUBO) assert(!S.ubo[point].buf.obj && !S.ubo[point].off && !S.ubo[point].size);
    buf_bind_set(&retained, 0, NULL);
    h_glDeleteBuffers(3, names);
}

#ifdef ADAPTED
// The upstream orphan paths dereference failed allocations. The Rust port
// must leave the old storage and serials intact and report OUT_OF_MEMORY.
static void failed_orphans(void) {
    trace = 0;
    GLuint name;
    h_glCreateBuffers(1, &name);
    h_glNamedBufferData(name, 64, source, 0x88e4);
    buf_t *b = buf_of(name);
    id<MTLBuffer> old = b->mb;
    g_done = 0;
    b->use = 7;
    for (fail_alloc = 1; fail_alloc <= 3; ++fail_alloc) {
        error = 0;
        h_glNamedBufferSubData(name, 1, 3, source + 7);
        assert(error == GL_OUT_OF_MEMORY && b->mb == old && b->use == 7);
        error = 0;
        assert(!h_glMapNamedBufferRange(name, 1, 3, GL_MAP_WRITE_BIT | GL_MAP_INVALIDATE_BUFFER_BIT));
        assert(error == GL_OUT_OF_MEMORY && b->mb == old && !b->mapped && b->use == 7);
        assert(!memcmp(old.contents, source, 64));
    }
    fail_alloc = 0;
    error = 0;
    h_glNamedBufferData(name, INTPTR_MAX, NULL, 0x88e4);
    assert(error == GL_OUT_OF_MEMORY && b->mb == old && b->use == 7);
    error = 0;
    h_glNamedBufferSubData(name, 0, 2, NULL);
    assert(error == GL_INVALID_VALUE && b->mb == old && b->use == 7);
    h_glDeleteBuffers(1, &name);
}
#endif

int main(void) {
    @autoreleasepool {
        g_dev = [HostDevice new];
        for (size_t i = 0; i < sizeof source; ++i) source[i] = next();
        for (unsigned i = 0; i < 2048; ++i) {
            @autoreleasepool { trial(i); }
        }
        assert(waits > 500 && commits > 100 && timeouts > 100 && allocations > 2000 && failures > 10);
        LOG("totals %u %u %u %u %u\n", waits, commits, timeouts, allocations, failures);
#ifdef ADAPTED
        failed_orphans();
#endif
        free(g_bufs);
        trace = 1;
        fences();
    }
}
