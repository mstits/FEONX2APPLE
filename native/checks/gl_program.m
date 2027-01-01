// Execute the pinned callbacks and the adapted callbacks under identical
// synthetic shader tables, including re-links and failed argument encoders.
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "types.inc"

typedef struct {
    prog_t p;
    shader_t vs, fs, other;
    unsigned encoder_calls;
} Fixture;
typedef struct {
    GLint value, count, len;
    GLenum type, error;
    char text[192], diagnostic[192];
} Reply;
static Fixture left, right, *current;
static Reply a, b, *out;
static const char *g_capture_compiler;
static const int program = 1, vertex = 2, fragment = 3, other = 4;
static unsigned round_id, comparisons;
static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }
static prog_t *prog_of(GLuint id) { return id == 1 ? &current->p : NULL; }
static shader_t *shader_of(GLuint id) {
    switch (id) {
        case 2: return &current->vs;
        case 3: return &current->fs;
        case 4: return &current->other;
        default: return NULL;
    }
}
static int check(GLuint id, int is_program) {
    if (is_program ? prog_of(id) != NULL : shader_of(id) != NULL) return 1;
    out->error = prog_of(id) || shader_of(id) ? GL_INVALID_OPERATION : GL_INVALID_VALUE;
    return 0;
}
#define SP_CHECK(id, is_program) check(id, is_program)
#define gl_error(e) do { if (!out->error) out->error = (e); } while (0)
#define RED1(...) do { static int once; if (!once++) snprintf(out->diagnostic, sizeof out->diagnostic, __VA_ARGS__); } while (0)
#define OLOG(...) do { if (0) fprintf(stderr, __VA_ARGS__); } while (0)
#define GLB GL
#define GL(fn, ret, ...) static ret o_##fn(__VA_ARGS__)
#include "original.inc"
#undef GL
#define GL(fn, ret, ...) static ret h_##fn(__VA_ARGS__)
#include "staged.inc"

// The test supplies Objective-C objects for just the selector and properties
// touched by the linked-program path. Neither mock can issue a GPU command.
@interface ProgramEncoder : NSObject
@property NSUInteger encodedLength, alignment;
@end
@implementation ProgramEncoder
@end
@interface ProgramFunction : NSObject
@property NSUInteger failure, expectedSlot;
@end
@implementation ProgramFunction
- (id<MTLArgumentEncoder>)newArgumentEncoderWithBufferIndex:(NSUInteger)slot {
    assert(slot == self.expectedSlot);
    current->encoder_calls++;
    ProgramEncoder *encoder = [ProgramEncoder new];
    encoder.encodedLength = self.failure == 1 ? 0 : 64;
    encoder.alignment = self.failure == 2 ? 512 : 256;
    return (id<MTLArgumentEncoder>)encoder;
}
@end

static uint32_t seed = 0x3510b32d;
static uint32_t next(void) { seed = seed * 1664525u + 1013904223u; return seed >> 6; }
#define LENGTH(x) (sizeof(x) / sizeof *(x))
static void begin(Fixture *f, Reply *r) {
    current = f;
    out = r;
    memset(out, 0xa5, sizeof *out);
    out->diagnostic[0] = 0;
    out->error = 0;
}
static int same_program(const prog_t *x, const prog_t *y) {
    if (x->linked != y->linked || x->validated != y->validated || x->serial != y->serial ||
        strcmp(x->validation_log, y->validation_log) || x->nu != y->nu ||
        x->nbm != y->nbm || x->nblk != y->nblk || x->nbind != y->nbind ||
        x->capbind != y->capbind || memcmp(x->amap, y->amap, sizeof x->amap) ||
        memcmp(x->ub_gen, y->ub_gen, sizeof x->ub_gen) ||
        !!x->u != !!y->u || !!x->blk != !!y->blk || !!x->bm != !!y->bm) return 0;
    if (x->nblk && memcmp(x->blk, y->blk, x->nblk * sizeof *x->blk)) return 0;
    if (x->nbm && memcmp(x->bm, y->bm, x->nbm * sizeof *x->bm)) return 0;
    for (int i = 0; i < x->nu; ++i) {
        const puni_t *u = &x->u[i], *v = &y->u[i];
        if (memcmp(u, v, offsetof(puni_t, array_units)) || u->loc != v->loc ||
            !!u->array_units != !!v->array_units ||
            (u->array_units && memcmp(u->array_units, v->array_units, u->count * sizeof(GLint)))) return 0;
    }
    for (int i = 0; i < x->nbind; ++i) {
        if (x->bind[i].index != y->bind[i].index || strcmp(x->bind[i].name, y->bind[i].name)) return 0;
    }
    for (int i = 0; i < 2; ++i) {
        if (!!x->fn[i] != !!y->fn[i] || !!x->ae[i] != !!y->ae[i] || !!x->ub[i] != !!y->ub[i]) return 0;
        if (x->ub[i] && memcmp(x->ub[i], y->ub[i], x->si[i]->ub_size + 16)) return 0;
    }
    return 1;
}
static void compare(const char *call, int line) {
    ++comparisons;
    if (memcmp(&a, &b, sizeof a) || !same_program(&left.p, &right.p) ||
        left.encoder_calls != right.encoder_calls || left.vs.len != right.vs.len ||
        left.vs.compiled != right.vs.compiled || !!left.vs.src != !!right.vs.src ||
        (left.vs.src && memcmp(left.vs.src, right.vs.src, left.vs.len + 1))) {
        fprintf(stderr, "%s at %d, round %u, values %d/%d, errors %#x/%#x, logs %s/%s\n",
                call, line, round_id, a.value, b.value, a.error, b.error, a.diagnostic, b.diagnostic);
        abort();
    }
}
#define PAIR(fn, ...) do { \
    begin(&left, &a); o_##fn(__VA_ARGS__); \
    begin(&right, &b); h_##fn(__VA_ARGS__); \
    compare(#fn, __LINE__); \
} while (0)
#define LOCATION(pr, key) do { \
    begin(&left, &a); out->value = o_glGetAttribLocation(pr, key); \
    begin(&right, &b); out->value = h_glGetAttribLocation(pr, key); \
    compare("glGetAttribLocation", __LINE__); \
} while (0)

typedef struct {
    shinfo si;
    shattr a[16];
    shuni u[12];
    shsamp t[8];
    shblk blocks[6];
    shbm members[18];
} Stage;
static Stage stages[2];

static void init_stage(Stage *s, int stage, unsigned mode) {
    memset(s, 0, sizeof *s);
    shinfo *info = &s->si;
    snprintf(info->key, sizeof info->key, "stage%d", stage);
    info->frag = stage;
    info->ub_size = next() % 128;
    info->nargs = 1 + next() % 32;
    info->arg_slot = stage;
    info->a = s->a; info->u = s->u; info->t = s->t;
    info->b = s->blocks; info->m = s->members;
    info->na = stage ? 0 : next() % 17;
    info->nu = next() % 13;
    info->nt = next() % 9;
    info->nb = next() % 7;
    info->nm = next() % 19;
    if (mode == 7) info->nb = 2;
    if (mode == 8) info->nt = 0;
    if (mode == 9) info->na = stage ? 0 : 16;
    if (mode == 10) info->nt = 1;
    if (mode == 11) info->nt = 2;
    if (mode == 13) { info->nu = 3; info->nt = 2; }
    if (mode == 14) { info->nb = 6; info->nm = 12; }
    if (mode == 15) { info->na = stage ? 0 : 4; info->nb = 1; info->nm = 1; }
    if (mode == 12) info->na = info->nu = info->nt = info->nb = info->nm = info->nargs = 0;
    for (int i = 0; i < info->na; ++i) {
        shattr *a = &s->a[i];
        snprintf(a->name, sizeof a->name, "attr%d", i);
        if (mode == 15 && i == 0) memset(a->name, 0x85, sizeof a->name - 1);
        a->slot = (i * 7 + 15) % 16;
        a->type = next() % (T_OTHER + 1);
    }
    for (int i = 0; i < info->nu; ++i) {
        shuni *u = &s->u[i];
        snprintf(u->name, sizeof u->name, "value%d", (i * 2 + stage * 3) % 10);
        u->type = next() % T_SAMP2D;
        u->off = next() % 256;
        u->count = next() % 5;
        u->stride = 16 * (next() % 4);
    }
    for (int i = 0; i < info->nt; ++i) {
        shsamp *t = &s->t[i];
        snprintf(t->name, sizeof t->name, "tex%d", i);
        if (mode == 13) strlcpy(t->name, s->u[i].name, sizeof t->name);
        t->slot = i + 1 + 3 * stage;
        t->sampler = (int)(next() % 8) - 1;
        t->unit = next() % 3 ? (int)(next() % NUNITS) : -1;
        t->type = T_SAMP2D + next() % (T_OTHER - T_SAMP2D);
        t->count = next() % 6;
        if (mode == 10) { t->unit = 0; t->count = stage ? 33 : 17; }
        if (mode == 11) { t->unit = -1; t->type = i ? T_SAMP2D : T_SAMPCUBE; }
    }
    for (int i = 0; i < info->nb; ++i) {
        shblk *block = &s->blocks[i];
        snprintf(block->name, sizeof block->name, "block%d", i);
        block->slot = (mode == 14 ? i % 2 : i) + stage * 2;
        block->size = 16 * (next() % 48);
        block->binding = next() % 2 ? i + 2 : -1;
        if (mode == 7 && i == 1) block->binding = stage;
    }
    for (int i = 0; i < info->nm; ++i) {
        shbm *m = &s->members[i];
        snprintf(m->name, sizeof m->name, "field%d", i % 7);
        m->slot = next() % 7 + stage * 2;
        if (mode == 15) { m->slot = stage * 2; memset(m->name, 0x83, sizeof m->name - 1); }
        m->count = next() % 8;
        m->stride = next() % 512;
        m->mstride = next() % 128;
        m->off = next();
        m->type = next() % T_SAMP2D;
        m->row_major = next() % 2;
    }
}

static void configure(Fixture *f, unsigned mode) {
    f->p.vs = mode == 1 ? 0 : vertex;
    f->p.fs = mode == 3 ? 0 : fragment;
    f->p.other = mode == 4 ? other : 0;
    f->p.deleted = round_id % 2;
    f->other.type = GL_GEOMETRY_SHADER;
    for (int i = 0; i < 2; ++i) {
        shader_t *s = i ? &f->fs : &f->vs;
        s->si = &stages[i].si;
        s->type = i ? GL_FRAGMENT_SHADER : GL_VERTEX_SHADER;
        s->deleted = round_id % 3 == 1;
        s->compiled = round_id % 4 == 1;
        ProgramFunction *fn = [ProgramFunction new];
        fn.expectedSlot = i;
        fn.failure = mode == 5U + i ? 1 + (round_id / 16) % 2 : 0;
        s->fn = mode == 2 && i ? nil : (id<MTLFunction>)fn;
    }
}

static void shader_source(void) {
    const char *parts[] = {"one", "2\0skip", "last line", "\x82\x95"};
    const GLint lengths[] = {-1, 6, 7, -1};
    int size = (int)(next() % 24) - 2, n = (int)(next() % 5);
    PAIR(glGetShaderSource, vertex, 24, &out->len, out->text);
    PAIR(glShaderSource, vertex, -1, parts, lengths);
    PAIR(glShaderSource, program, n, parts, NULL);
    PAIR(glShaderSource, vertex, n, parts, NULL);
    PAIR(glGetShaderSource, vertex, size, &out->len, out->text);
    PAIR(glGetShaderSource, vertex, size, NULL, NULL);
    PAIR(glShaderSource, vertex, 4, parts, lengths);
    assert(!memcmp(left.vs.src, right.vs.src, 19));
    PAIR(glGetShaderSource, vertex, size, &out->len, out->text);
    PAIR(glGetShaderInfoLog, 0, size, &out->len, out->text);
    PAIR(glGetShaderInfoLog, vertex, 0, NULL, NULL);
    const GLenum props[] = {GL_COMPILE_STATUS, GL_INFO_LOG_LENGTH, GL_SHADER_TYPE, GL_SHADER_SOURCE_LENGTH, GL_DELETE_STATUS, 0xf00};
    for (size_t i = 0; i < LENGTH(props); ++i) {
        PAIR(glGetShaderiv, vertex, props[i], &out->value);
        PAIR(glGetShaderiv, fragment, props[i], &out->value);
    }
    PAIR(glGetShaderiv, 0, GL_SHADER_TYPE, &out->value);
    PAIR(glShaderSource, vertex, 0, NULL, NULL);
    PAIR(glGetShaderiv, vertex, GL_SHADER_SOURCE_LENGTH, &out->value);
}

static void reflect(void) {
    static const GLenum properties[] = { GL_LINK_STATUS, GL_VALIDATE_STATUS, GL_INFO_LOG_LENGTH,
        GL_ACTIVE_UNIFORMS, GL_ACTIVE_UNIFORM_MAX_LENGTH, 0x8a35, 0x8a36, GL_ATTACHED_SHADERS,
        GL_ACTIVE_ATTRIBUTES, GL_ACTIVE_ATTRIBUTE_MAX_LENGTH, GL_DELETE_STATUS, 0x400 };
    PAIR(glValidateProgram, program);
    for (size_t i = 0; i < LENGTH(properties); ++i) {
        PAIR(glGetProgramiv, program, properties[i], &out->value);
    }
    int size = (int)(next() % 68) - 2;
    PAIR(glGetProgramInfoLog, program, size, &out->len, out->text);
    PAIR(glGetProgramInfoLog, program, 192, NULL, out->text);
    PAIR(glGetProgramInfoLog, 0, size, &out->len, NULL);
    PAIR(glGetProgramiv, vertex, GL_LINK_STATUS, &out->value);
    PAIR(glValidateProgram, 0);
    for (int i = 0; i < stages[0].si.na; ++i) {
        LOCATION(program, stages[0].a[i].name);
        int cap = (int)(next() % 10) - 1;
        PAIR(glGetActiveAttrib, program, i, cap, &out->len, &out->count, &out->type, out->text);
        PAIR(glGetActiveAttrib, program, i, 192, NULL, NULL, NULL, out->text);
    }
    LOCATION(program, "missing");
    LOCATION(0, "missing");
    PAIR(glGetActiveAttrib, program, 0, 1, &out->len, &out->count, &out->type, NULL);
    PAIR(glGetActiveAttrib, program, UINT32_MAX, 192, &out->len, &out->count, &out->type, out->text);
    PAIR(glGetActiveAttrib, vertex, 0, 192, &out->len, &out->count, &out->type, out->text);
}

static void cleanup(Fixture *f) {
    prog_clear(&f->p);
    for (int i = 0; i < f->p.nbind; ++i) free(f->p.bind[i].name);
    free(f->p.bind); f->p.bind = NULL; f->p.nbind = f->p.capbind = 0;
    free(f->vs.src); f->vs.src = NULL; f->vs.len = 0;
    f->vs.fn = f->fs.fn = nil;
}

static void exercise(unsigned mode) {
    for (int i = 0; i < 2; ++i) init_stage(&stages[i], i, mode);
    configure(&left, mode);
    configure(&right, mode);
    g_capture_compiler = (round_id / 16) % 2 ? "enabled" : NULL;
    shader_source();
    PAIR(glBindAttribLocation, program, 16, "attr0");
    PAIR(glBindAttribLocation, program, 0, NULL);
    PAIR(glBindAttribLocation, vertex, 0, "attr1");
    unsigned names = next() % 30;
    for (unsigned i = 0; i < names; ++i) {
        char key[48];
        snprintf(key, sizeof key, "attr%u", i);
        unsigned index = next() % 16;
        PAIR(glBindAttribLocation, program, index, key);
    }
    PAIR(glBindAttribLocation, program, 14, "attr0");
    PAIR(glBindAttribLocation, program, 15, "attr0");
    PAIR(glLinkProgram, program);
    reflect();
    if (left.p.linked) {
        for (int i = 0; i < left.p.nu; ++i) {
            if (!is_samp(left.p.u[i].type)) continue;
            puni_t *x = &left.p.u[i], *y = &right.p.u[i];
            int unit = round_id % 2 ? -1 : NUNITS;
            if (x->count) x->array_units[x->count - 1] = y->array_units[y->count - 1] = unit;
            else x->unit = y->unit = unit;
            PAIR(glValidateProgram, program);
            break;
        }
    }
    // Attribute bindings only affect a subsequent link. Replace both stages
    // and relink the same handle to check cleanup of partial and valid tables.
    PAIR(glBindAttribLocation, program, 7, "attr0");
    LOCATION(program, "attr0");
    PAIR(glLinkProgram, 0);
    configure(&left, 0);
    configure(&right, 0);
    PAIR(glLinkProgram, program);
    reflect();
    cleanup(&left);
    cleanup(&right);
}

// Out-of-range unsigned shader row sizes can arrive as negative ints. Do
// not run the original allocation expression on these malformed values.
static void malformed_size(void) {
    for (int i = 0; i < 2; ++i) {
        init_stage(&stages[0], 0, 0);
        init_stage(&stages[1], 1, 0);
        configure(&right, 0);
        stages[i].si.ub_size = i ? INT32_MIN : -1;
        begin(&right, &b);
        h_glLinkProgram(program);
        assert(!right.p.linked && !right.p.ub[i]);
        assert(!right.p.blk && !right.p.bm);
        h_glValidateProgram(program);
        assert(!right.p.validated);
        cleanup(&right);
    }
}

int main(void) {
    for (round_id = 0; round_id < 3200; ++round_id) {
        @autoreleasepool { exercise(round_id % 16); }
    }
    @autoreleasepool { malformed_size(); }
    printf("GL programs: %u synthetic programs, %u matching callback comparisons\n", round_id, comparisons);
    return 0;
}
