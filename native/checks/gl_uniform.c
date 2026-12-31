// Pinned and staged GL calls operate on distinct programs. Compare all storage,
// output canaries, generation counters, errors and one-shot diagnostics.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "types.inc"

typedef struct {
    int linked, nu, nblk, nbm;
    puni_t *u;
    pblk_t *blk;
    pbm_t *bm;
    uint8_t *ub[2];
    uint64_t ub_gen[2];
    const shinfo *si[2];
} prog_t;

enum { CAP = 8192, ELEMENTS = 80 };
typedef struct {
    prog_t p;
    shinfo si[2];
    puni_t u[3];
    pblk_t blocks[3];
    pbm_t members[5];
    GLint units[3][ELEMENTS];
    _Alignas(16) uint8_t data[2][CAP];
} Fixture;
typedef struct {
    GLint values[24], length, count;
    GLuint indices[16], type;
    char name[128];
    GLenum error;
    char diagnostic[128], caller[64];
} Reply;

static Fixture left, right, *current;
static Reply a, b, *out;
static struct { GLuint prog; } S;
static prog_t *prog_of(GLuint n) { return n == 1 ? &current->p : NULL; }
static void error_at(GLenum e, const char *fn) {
    if (!out->error) out->error = e;
    if (!strncmp(fn, "o_", 2) || !strncmp(fn, "h_", 2)) fn += 2;
    if (!strcmp(fn, "original_target")) fn = "program_uniform_target";
    strlcpy(out->caller, fn, sizeof out->caller);
}
static int check(GLuint n, const char *fn) {
    if (prog_of(n)) return 1;
    error_at(n == 2 ? GL_INVALID_OPERATION : GL_INVALID_VALUE, fn);
    return 0;
}
#define SP_CHECK(n, is_program) check(n, __func__)
#define gl_error(e) error_at(e, __func__)
#define RED1(...) do { static int once; if (!once++) snprintf(out->diagnostic, sizeof out->diagnostic, __VA_ARGS__); } while (0)
#define GL(name, ret, ...) static ret o_##name(__VA_ARGS__)
#define h_glProgramUniform4fv o_glProgramUniform4fv
#define uni_write original_write
#define uni_read original_read
#define uni_floats original_floats
#define uni_ints original_ints
#define program_uniform_target original_target
#include "original.inc"
#undef program_uniform_target
#undef uni_ints
#undef uni_floats
#undef uni_read
#undef uni_write
#undef h_glProgramUniform4fv
#undef UMAT
#undef GL
#define GL(name, ret, ...) static ret h_##name(__VA_ARGS__)
#include "staged.inc"

static unsigned round_id, comparisons;
static uint32_t seed = 0xca1f15d2;
static uint32_t next(void) { seed = seed * 1664525u + 1013904223u; return seed >> 6; }
static void reset(Fixture *f, Reply *r) {
    current = f;
    out = r;
    memset(out, 0xa5, sizeof *out);
    out->error = 0;
    out->diagnostic[0] = out->caller[0] = 0;
}
static void compare(const char *call, int line) {
    ++comparisons;
    if (memcmp(&a, &b, sizeof a) ||
        memcmp(left.data, right.data, sizeof left.data) ||
        memcmp(left.p.ub_gen, right.p.ub_gen, sizeof left.p.ub_gen) ||
        memcmp(left.units, right.units, sizeof left.units) ||
        memcmp(left.blocks, right.blocks, sizeof left.blocks) ||
        left.u[0].unit != right.u[0].unit || left.u[1].unit != right.u[1].unit ||
        left.u[2].unit != right.u[2].unit) {
        fprintf(stderr, "round %u %s line %d kind=%u errors %#x/%#x from %s/%s\n",
                round_id, call, line, left.u[1].type, a.error, b.error, a.caller, b.caller);
        abort();
    }
}
#define PAIR(fn, ...) do { \
    reset(&left, &a); o_##fn(__VA_ARGS__); \
    reset(&right, &b); h_##fn(__VA_ARGS__); \
    compare(#fn, __LINE__); \
} while (0)
#define QUERY(fn, ...) do { \
    reset(&left, &a); out->type = o_##fn(__VA_ARGS__); \
    reset(&right, &b); out->type = h_##fn(__VA_ARGS__); \
    compare(#fn, __LINE__); \
} while (0)

static void init(Fixture *f, unsigned r, unsigned kind, int count, int stages, int stride) {
    memset(f, 0, sizeof *f);
    f->p = (prog_t){.linked = 1, .nu = 3, .nblk = 3, .nbm = 5,
        .u = f->u, .blk = f->blocks, .bm = f->members, .si = {&f->si[0], &f->si[1]},
        .ub = {f->data[0], f->data[1]}, .ub_gen = {r, r % 3 ? r * 2 : UINT64_MAX}};
    f->u[0] = (puni_t){.name = "scalar", .type = T_SAMP2D, .unit = -4, .loc = 1};
    f->u[1] = (puni_t){.name = "lights[1].color", .type = kind, .count = count, .loc = 2,
        .off = {stages & 1 ? 16 : -1, stages & 2 ? 48 : -1}, .stride = {stride, stride ? stride + 16 : 0},
        .unit = -17, .array_units = count ? f->units[1] : NULL};
    f->u[2] = (puni_t){.name = "weights", .type = T_FLOAT, .count = 2, .loc = 2 + (count ? count : 1),
        .off = {0, -1}, .stride = {4, 0}};
    for (int i = 0; i < count; ++i) f->units[1][i] = i + 5;
    for (int i = 0; i < 2; ++i) {
        f->si[i].ub_size = CAP - 16;
        memset(f->data[i], i ? 0x40 : 0x3f, CAP);
    }
    for (int i = 0; i < 3; ++i) {
        pblk_t *block = &f->blocks[i];
        snprintf(block->name, sizeof block->name, "block%d", i);
        block->size = 64 + i * 16 + r;
        block->binding = (r + i) % NUBO;
        block->slot[0] = i - 1;
        block->slot[1] = 1 - i;
    }
    for (int i = 0; i < 5; ++i) {
        pbm_t *m = &f->members[i];
        snprintf(m->name, sizeof m->name, "block%d.member%d", i % 2, i);
        m->blk = i % 2;
        m->count = (r + i) % 4;
        m->off = 32 * i + r;
        m->stride = 32;
        m->mstride = 16;
        m->row_major = i & 1;
        m->type = (kind + i) % (T_OTHER + 1);
    }
}

#define LEN(x) (sizeof(x) / sizeof *(x))
static void reflect(unsigned r) {
    const char *names[] = {"scalar", "scalar[0]", "lights[1].color", "lights[1].color[0]",
        "lights[1].color[1]", "weights[0]", "weights", "block0.member0", "block1.member3[0]",
        "missing", NULL};
    const char *locations[] = {"weights[1]", "weights[2]", "weights[-1]", "weights[ 1a]",
        "scalar[0]", "lights[1].color[0]", "lights[1].color[1]", "lights[1].color[-1]",
        "lights[1].color", "lights[1]", "lights[1].color[60]", "weights[]",
        "weights[0000000000000000000000000000000000000000000000000000000001]"};
    for (size_t i = 0; i < LEN(locations); ++i) QUERY(glGetUniformLocation, 1, locations[i]);
    QUERY(glGetUniformLocation, 0, "weights");
    QUERY(glGetUniformBlockIndex, 1, "block2");
    QUERY(glGetUniformBlockIndex, 1, NULL);
    QUERY(glGetUniformBlockIndex, r % 4, "absent");
    PAIR(glGetUniformIndices, 1, LEN(names), names, out->indices);
    PAIR(glGetUniformIndices, 1, 5, NULL, out->indices);
    PAIR(glGetUniformIndices, r % 4, -1, NULL, out->indices);
    int size = (int)(next() % 25) - 2;
    GLuint index = next() % 10;
    PAIR(glGetActiveUniform, 1, index, size, &out->length, &out->count, &out->type, out->name);
    PAIR(glGetActiveUniform, 1, index, 128, NULL, NULL, NULL, out->name);
    PAIR(glGetActiveUniform, r % 4, 1, size, &out->length, &out->count, &out->type, NULL);
    PAIR(glGetActiveUniformName, 1, index, size, &out->length, out->name);
    PAIR(glGetActiveUniformName, r % 4, index, size, NULL, NULL);
    GLuint ids[] = {1, 0, 2, 4, 3, 7, 5, 6, UINT32_MAX};
    for (GLenum property = 0x8a37; property <= 0x8a3e; ++property) {
        PAIR(glGetActiveUniformsiv, 1, 8, ids, property, out->values);
        PAIR(glGetActiveUniformsiv, 1, 9, ids, property, out->values);
    }
    PAIR(glGetActiveUniformsiv, 1, 1, ids, 0x92da, out->values);
    PAIR(glGetActiveUniformsiv, 1, 1, ids, 0x92db, out->values);
    PAIR(glGetActiveUniformsiv, r % 4, -1, ids, 0, out->values);
    PAIR(glGetActiveUniformsiv, 1, 0, NULL, 0x8a37, NULL);
    GLuint block = r % 4, binding = next() % 80;
    PAIR(glUniformBlockBinding, 1, block, binding);
    PAIR(glUniformBlockBinding, 1, 0, NUBO);
    PAIR(glGetActiveUniformBlockName, 1, block, size, &out->length, out->name);
    PAIR(glGetActiveUniformBlockName, r % 4, 0, size, NULL, NULL);
    for (GLenum property = 0x8a3f; property <= 0x8a46; ++property) {
        PAIR(glGetActiveUniformBlockiv, 1, block, property, out->values);
    }
    PAIR(glGetShaderPrecisionFormat, GL_VERTEX_SHADER, 0x8df0 + r % 6, out->values, &out->count);
    PAIR(glGetShaderPrecisionFormat, GL_FRAGMENT_SHADER, 0, NULL, NULL);
}

static void read_back(int location) {
    PAIR(glGetUniformfv, 1, location, (GLfloat *)out->values);
    PAIR(glGetUniformiv, 1, location, out->values);
    PAIR(glGetUniformuiv, 1, location, (GLuint *)out->values);
}

static void transfer(unsigned r, int count) {
    GLfloat floats[ELEMENTS * 16];
    GLint ints[ELEMENTS * 4];
    GLuint uints[ELEMENTS * 4];
    for (size_t i = 0; i < LEN(floats); ++i) floats[i] = ((int)(next() % 1000000) - 500000) * 0.125f;
    for (size_t i = 0; i < LEN(ints); ++i) {
        ints[i] = (int)next() - 30000000;
        uints[i] = next() * 113u;
    }
    GLint loc = 2 + (count ? (int)(next() % count) : 0);
    GLsizei n = next() % 3 ? (int)(next() % ELEMENTS) - 2 : ELEMENTS;
    S.prog = 1;
    read_back(loc);
    PAIR(glUniform1i, 1, ints[0]);
    read_back(1);
    PAIR(glUniform1f, loc, floats[0]);
    PAIR(glUniform2f, loc, floats[0], floats[1]);
    PAIR(glUniform3f, loc, floats[0], floats[1], floats[2]);
    PAIR(glUniform4f, loc, floats[0], floats[1], floats[2], floats[3]);
    PAIR(glUniform1fv, 2, n, floats);
    PAIR(glUniform2fv, loc, n, floats);
    PAIR(glUniform3fv, 2, n, floats);
    PAIR(glUniform4fv, loc, n, floats);
    read_back(loc);
    PAIR(glUniform1iv, 2, n, ints);
    PAIR(glUniform2iv, loc, n, ints);
    PAIR(glUniform3iv, 2, n, ints);
    PAIR(glUniform4iv, loc, n, ints);
    read_back(loc);
    PAIR(glProgramUniform1i, 1, loc, ints[1]);
    PAIR(glProgramUniform4f, 1, loc, floats[3], floats[0], floats[1], floats[2]);
    PAIR(glProgramUniform4fv, 1, loc, n, floats);
    PAIR(glProgramUniform4fv, 1, -1, -1, NULL);
    PAIR(glProgramUniform4fv, 1, 0, 0, NULL);
    PAIR(glProgramUniform1i, r % 4, -1, 7);
    PAIR(glProgramUniform1i, 1, -2, 7);
    PAIR(glUniform1fv, -1, 3, NULL);
    PAIR(glUniform1iv, loc, 0, NULL);
    PAIR(glUniform1iv, loc, -1, NULL);
    read_back(0);
    read_back(-1);
    read_back(12345);
    static const uint32_t flags[] = {0, 0x100, 0xff, 1, 0x101};
    uint32_t transpose = flags[next() % LEN(flags)];
    PAIR(glUniformMatrix2fv, loc, n, transpose, floats);
    PAIR(glUniformMatrix3fv, loc, n, transpose, floats);
    PAIR(glUniformMatrix4fv, loc, n, transpose, floats);
    PAIR(glUniformMatrix2x3fv, loc, n, transpose, floats);
    PAIR(glUniformMatrix2x4fv, loc, n, transpose, floats);
    PAIR(glUniformMatrix3x2fv, loc, n, transpose, floats);
    PAIR(glUniformMatrix3x4fv, loc, n, transpose, floats);
    PAIR(glUniformMatrix4x2fv, loc, n, transpose, floats);
    PAIR(glUniformMatrix4x3fv, loc, n, transpose, floats);
    read_back(loc);
    PAIR(glUniform1uiv, 2, n, uints);
    PAIR(glUniform2uiv, loc, n, uints);
    PAIR(glUniform3uiv, 2, n, uints);
    PAIR(glUniform4uiv, loc, n, uints);
    // Clip each stage independently while retaining its generation change.
    left.si[0].ub_size = right.si[0].ub_size = next() % 48;
    left.si[1].ub_size = right.si[1].ub_size = next() % 160;
    PAIR(glUniformMatrix4fv, 2, ELEMENTS, transpose, floats);
    PAIR(glUniform4fv, loc, n, floats);
    S.prog = 0;
    PAIR(glUniform1iv, 1, 1, ints);
    PAIR(glProgramUniform1i, 1, 1, -23);
    PAIR(glGetUniformiv, 2, loc, out->values);
    left.p.linked = right.p.linked = 0;
    PAIR(glProgramUniform4fv, 1, -1, -1, NULL);
    PAIR(glProgramUniform1i, 1, loc, 1);
    PAIR(glGetUniformIndices, 1, 2, NULL, out->indices);
    PAIR(glGetActiveUniformName, 1, 0, 32, &out->length, out->name);
    QUERY(glGetUniformLocation, 1, "scalar");
    QUERY(glGetUniformBlockIndex, 1, "block1");
    PAIR(glUniformBlockBinding, 1, 1, 12);
    read_back(loc);
    // Relink the same handle with no rows and no backing tables.
    left.p = right.p = (prog_t){.linked = 1};
    left.p.si[0] = &left.si[0]; left.p.si[1] = &left.si[1];
    right.p.si[0] = &right.si[0]; right.p.si[1] = &right.si[1];
    PAIR(glGetActiveUniform, 1, 0, 12, &out->length, &out->count, &out->type, out->name);
    PAIR(glProgramUniform4fv, 1, 1, 1, floats);
    QUERY(glGetUniformLocation, 1, "weights");
    QUERY(glGetUniformBlockIndex, 1, "block1");
    read_back(loc);
}

// Outside the reference implementation's defined domain, independently
// require oversized shader rows to leave storage and outputs untouched.
static void malformed_size(void) {
    static const int sizes[] = {-1, -16, -17, INT32_MIN};
    for (size_t i = 0; i < LEN(sizes); ++i) {
        init(&right, 77, T_VEC4, 1, 3, 0);
        right.si[0].ub_size = right.si[1].ub_size = sizes[i];
        reset(&right, &b);
        left = right;
        a = b;
        S.prog = 1;
        h_glUniform4f(2, 1, 2, 3, 4);
        h_glGetUniformfv(1, 2, (GLfloat *)out->values);
        assert(!memcmp(left.data, right.data, sizeof left.data));
        assert(!memcmp(left.p.ub_gen, right.p.ub_gen, sizeof left.p.ub_gen));
        assert(!memcmp(&a, &b, sizeof a));
    }
}

int main(void) {
    static const int counts[] = {0, 1, 2, 4, 8, 17, 23, 65, ELEMENTS};
    for (round_id = 0; round_id < 200 * (T_OTHER + 1); ++round_id) {
        unsigned kind = round_id % (T_OTHER + 1);
        assert(kind == T_OTHER || tcode(g_tnames[kind]) == (int)kind);
        int count = counts[next() % LEN(counts)];
        int stages = next() % 4, stride = next() % 2 ? 64 : 0;
        init(&left, round_id, kind, count, stages, stride);
        init(&right, round_id, kind, count, stages, stride);
        reflect(round_id);
        transfer(round_id, count);
    }
    malformed_size();
    printf("GL uniforms: %u synthetic programs, %u matching callback comparisons\n", round_id, comparisons);
    return 0;
}
