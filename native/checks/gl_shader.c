// Pinned parser and installed adapter, driven through the same FILE interface.
// All tables are generated in memory. Metal objects are outside this test.
#include <assert.h>
#include <errno.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define LENGTH(a) (sizeof(a) / sizeof((a)[0]))
#define GLOG(...) dm_log("[dm] [gl] " __VA_ARGS__)
static char diagnostics[2][65536];
static int staged;
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    char *log = diagnostics[staged];
    size_t len = strlen(log), avail = sizeof diagnostics[0] - len;
    int rc = vsnprintf(log + len, avail, fmt, ap);
    assert(rc >= 0 && (size_t)rc + 1 < avail);
    strcat(log, "\n");
    va_end(ap);
}
static void *zalloc(size_t size) {
    void *p = calloc(1, size);
    assert(p);
    return p;
}
#include "reference.inc"
#include "imports.inc"

static void original_table(FILE *f, const char *p, int from_tr) {
    void *tbuf = NULL;
#include "original.inc"
}
static shinfo *got;
static int ngot;
#define g_sh got
#define g_nsh ngot
static void staged_table(FILE *f, const char *p, int from_tr) {
    void *tbuf = NULL;
#include "staged.inc"
}
#undef g_sh
#undef g_nsh

static int original_capture(FILE *f, shinfo *out) {
#include "original_capture.inc"
        *out = info;
        return 1;
    }
    return 0;
}
static int staged_capture(FILE *f, shinfo *out) {
#include "staged_capture.inc"
        *out = info;
        return 1;
    }
    return 0;
}

static unsigned rounds, rows, captured;
static void zero(const void *p, size_t len) {
    const uint8_t *b = p;
    while (len--) assert(!*b++);
}
static void compare(const shinfo *a, const shinfo *b) {
    assert(!memcmp(a->key, b->key, sizeof a->key));
    assert(a->frag == b->frag && a->depth_output == b->depth_output && a->clip == b->clip);
    assert(a->ub_slot == b->ub_slot && a->ub_size == b->ub_size);
    assert(a->arg_slot == b->arg_slot && a->nargs == b->nargs);
    assert(a->na == b->na && a->nu == b->nu && a->nt == b->nt && a->nb == b->nb && a->nm == b->nm);
#define EACH(field, n) \
    assert(a->field && b->field); \
    zero(b->field + b->n, sizeof *b->field); \
    for (int i = 0; i < b->n; ++i)
#define NAMED(field) assert(!memcmp(a->field[i].name, b->field[i].name, sizeof a->field[i].name))
#define SAME(field, member) assert(a->field[i].member == b->field[i].member)
    EACH(a, na) {
        NAMED(a); SAME(a, slot); SAME(a, type);
    }
    EACH(u, nu) {
        NAMED(u); SAME(u, off); SAME(u, count); SAME(u, stride); SAME(u, type);
    }
    EACH(t, nt) {
        NAMED(t); SAME(t, slot); SAME(t, count); SAME(t, type); SAME(t, sampler); SAME(t, unit);
    }
    EACH(b, nb) {
        NAMED(b); SAME(b, slot); SAME(b, size); SAME(b, binding);
    }
    EACH(m, nm) {
        NAMED(m); SAME(m, slot); SAME(m, count); SAME(m, stride); SAME(m, mstride);
        SAME(m, off); SAME(m, type); SAME(m, row_major);
    }
#undef EACH
#undef NAMED
#undef SAME
}

typedef struct {
    const char *bytes;
    size_t left;
    int fail, closed;
} Stream;
static int read_input(void *ctx, char *buf, int len) {
    Stream *s = ctx;
    if (s->left == 0 && s->fail) {
        errno = EIO;
        return -1;
    }
    if ((size_t)len > s->left) len = (int)s->left;
    memcpy(buf, s->bytes, len);
    s->bytes += len;
    s->left -= len;
    return len;
}
static int close_input(void *ctx) {
    ((Stream *)ctx)->closed++;
    return 0;
}
static FILE *open_input(Stream *s) {
    FILE *f = funopen(s, read_input, NULL, NULL, close_input);
    assert(f);
    return f;
}
static void check_log(const char *input) {
    if (strcmp(diagnostics[0], diagnostics[1])) {
        fprintf(stderr, "Case %u %.200s\nexpected %sreceived %s\n", rounds, input, diagnostics[0], diagnostics[1]);
        abort();
    }
    diagnostics[0][0] = diagnostics[1][0] = 0;
}

static void trial(const char *input, size_t len, int fail, int keep) {
    ++rounds;
    Stream src = {input, len, fail, 0}, x = src, y = src;
    shinfo a, b;
    FILE *f = open_input(&x), *g = open_input(&y);
    staged = 0;
    int expected = original_capture(f, &a);
    staged = 1;
    int actual = staged_capture(g, &b);
    check_log(input);
    assert(expected == actual);
    assert(feof(f) == feof(g) && ferror(f) == ferror(g));
    int c;
    do {
        c = fgetc(f);
        assert(c == fgetc(g));
    } while (c != EOF);
    assert(!fclose(f) && !fclose(g) && x.closed == 1 && y.closed == 1);
    if (expected) {
        ++captured;
        compare(&a, &b);
        sh_free(&a);
        sh_free(&b);
    }

    x = y = src;
    staged = 0;
    original_table(open_input(&x), "synthetic.tsv", rounds & 1);
    staged = 1;
    staged_table(open_input(&y), "synthetic.tsv", rounds & 1);
    check_log(input);
    assert(x.closed == 1 && y.closed == 1 && g_nsh == ngot);
    for (int i = 0; i < g_nsh; ++i) {
        compare(&g_sh[i], &got[i]);
        if (!keep) {
            ++rows;
            sh_free(&g_sh[i]);
            sh_free(&got[i]);
        }
    }
    if (!keep) {
        free(g_sh); free(got);
        g_sh = got = NULL;
        g_nsh = ngot = 0;
    }
}
static void run(const char *input) { trial(input, strlen(input), 0, 0); }
#define HEADER "# GL shader ABI 5\n"
#define ROW "0123456789abcdef\tvert\t"
#define VALID ROW "r:0:1 a:x=0:vec2\n"

static void file_cases(void) {
    run("");
    run("\n");
    run(HEADER);
    run("# GL shader ABI 3");
    run("# GL shader ABI 2\r");
    run("# GL shader ABI 4 \n" VALID);
    run(HEADER "\r\n" VALID);
    run(HEADER "#0123456789abcde\tfrag\tr:-1:0\n" VALID);
    run(HEADER VALID VALID "xy\tvert\tr:0:1\n");
    run(HEADER ROW "r:-1:0\textra\tinvalid\n");
    run(HEADER ROW "r:0:1 u:\xff=0:uint:1:0\r\n");
    const char nul[] = HEADER ROW "r:0:1\0 n:bogus\n" VALID;
    trial(nul, sizeof nul - 1, 0, 0);
    trial("", 0, 1, 0);
    // Consecutive rounds alternate disk and trailer diagnostics.
    trial(HEADER VALID, strlen(HEADER VALID), 1, 0);
    trial(HEADER VALID, strlen(HEADER VALID), 1, 0);

    char doc[200000];
    for (int i = 0; i < 256; ++i) {
        int n = snprintf(doc, sizeof doc, "# GL shader ABI %d%s%s%s", i % 9,
                         i & 1 ? "\r\n" : "\n", i % 3 ? "# skip\n" : "", VALID);
        // Inject a read failure before, within or after the ABI line.
        trial(doc, i % (n + 1), 1, 0);
    }
    for (int i = -3; i <= 3; ++i) {
        strcpy(doc, HEADER);
        memset(doc + strlen(HEADER), '#', 65535 + i);
        strcpy(doc + strlen(HEADER) + 65535 + i, VALID VALID);
        run(doc);
    }
    // Force growth twice, then append, preserving previously parsed entries.
    size_t len = strlen(strcpy(doc, HEADER));
    for (unsigned i = 0; i < 2300; ++i) {
        len += snprintf(doc + len, sizeof doc - len, "%016x\t%s\tr:0:8 t:p=0:1:samplerCube:%d\n",
                        (i * 2246822519u) % 1024, i & 2 ? "frag" : "vert", i % 96);
        assert(len < sizeof doc);
    }
    trial(doc, len, 0, 1);
    assert(g_nsh == 2300);
    trial("bad\n", 4, 0, 1);
    run(HEADER VALID);
}

static void resource_cases(void) {
    static const char *const forms[] = {
        "", "r:0:0", "r:-1:0", "r:1:1", "r:0:-1", "r:0:512", "r:0:513", "r:+0: 1",
        "r:0:1junk", "r:0:1 a:foo=16:int", "r:0:1 a:foo=-1:int", "r:0:1 a:=0:bool",
        "r:0:1 a:x=1:vec4\r", "r:0:2 u:u=65537:bad:65539:-1junk b:1:2 b:0:7x",
        "r:0:1 t:x=1:-1:sampler2D", "r:0:1 t:x=0:1:sampler2D", "r:0:1 t:x=0:-2:sampler2D",
        "r:0:1 t:x=0:-1:sampler2D:95", "r:0:1 t:x=0:-1:sampler2D:96", "r:0:1 t:x=0:-1:sampler2D:-2",
        "r:0:1 t:x=0:0:sampler2D:0:", "r:0:1 t:x=0:0:sampler2D:0:1x", "r:0:2 t:x=0:-1:t:0:2",
        "r:0:1 n:a=0:32", "r:0:1 n:a=0:32:0", "r:0:1 n:a=0:32:-1", "r:0:1 n:a=0:32:72",
        "r:0:1 n:a=0:32:71", "r:0:1 n:a=0:32:1x", "r:0:1 n:a=1:32", "r:0:1 nonsense",
        "r:0:1 m:a=0:4:int:2:3:4:2", "r:0:1 m:a=1:4:int:2:3:4:0", "r:0:1 m:a=0:4:int:2:3:4:0x",
        "r:-1:0 b:0:0", "r:0:1 b:0:4294967295", "r:0:1 a:v=0:vec3 n:bad d:1 c:1",
        "r:0:1 t:x=0:0:1234567890123456789012345678901", "r:0:1 t:x=0:0:12345678901234567890123456789012",
    };
    static const char *const numbers[] = {
        "-1", "+3", "0", "65536", "2147483649", "4294967296", "9223372036854775809",
        "18446744073709551616", "-18446744073709551615", "-18446744073709551616", "-9223372036854775810",
        "0x2", "++1", "\v2", "+", "007", "1.2"
    };
    char doc[4096];
    for (size_t i = 0; i < LENGTH(forms); ++i) {
        snprintf(doc, sizeof doc, HEADER ROW "%s\n" VALID, forms[i]);
        run(doc);
    }
    for (size_t i = 0; i < LENGTH(numbers); ++i) {
        const char *v = numbers[i];
        snprintf(doc, sizeof doc, HEADER ROW "r:0:8 u:a=%s:float:1:0\n" ROW "r:0:8 t:b=0:%s:unknown\n"
                 ROW "r:0:8 b:0:%s\n" ROW "r:0:%s", v, v, v, v);
        run(doc);
    }
    for (int i = 1; i <= 520; ++i) {
        snprintf(doc, sizeof doc, HEADER ROW "r:0:4 a:%0*d=1:bool m:%0*d=0:0:float:1:2:3:1 b:0:%0*d\n"
                 ROW "r:0:1 n:%0*d=0:4\n", i, 1, i, 2, i, 3, i, 4);
        run(doc);
    }
    for (unsigned i = 0; i < 1024; ++i) {
        const char *ty = g_tnames[i % T_OTHER];
        int len = snprintf(doc, sizeof doc, "# GL shader ABI %u\r\n%016x\t%s\tr:0:512  c:1 d:1 "
            "a:position=%u:%s  u:color=%u:%s:%u:%u t:image=%u:%d:%s:%d:%u "
            "b:511:%u n:block=%u:%u:%u m:block.val=%u:%u:%s:%u:%u:%u:%u\tunused\n",
            2 + i % 4, i * 2654435761u, i & 4 ? "frag" : "vert", i % 17, ty,
            i * 671u, ty, i * 3001u, i % 256, i % 400, (int)(i % 300) - 1, ty, (int)(i % 16) - 1,
            i % 80, i * 77, i % 500, i * 65537u, i % 72, i % 500, i * 1777, ty,
            i, i * 181, i * 123, i & 1);
        assert(len > 0 && (size_t)len < sizeof doc);
        run(doc);
        // Vary delimiters and field widths, including non-UTF8 bytes.
        static const char changes[] = "\t =:\r+-!\xff";
        doc[40 + i * 131 % (len - 40)] = changes[i % (sizeof changes - 1)];
        run(doc);
    }
    for (unsigned i = 0; i < 1024; ++i) {
        snprintf(doc, sizeof doc, HEADER ROW "r:0:%u t:tex=%u:%d:sampler2D:%d:%u\n",
                 i % 513, i * 17 % 200, (int)(i * 91 % 191) - 2, (int)(i * 7 % 100) - 2, i % 101);
        run(doc);
    }
}

int main(void) {
    file_cases();
    resource_cases();
    assert(rounds > 3000 && rows > 3000 && captured > 1000);
    printf("GL shader tables: %u synthetic file pairs, %u sorted rows, %u capture rows matched\n",
           rounds, rows, captured);
    return 0;
}
