// Differential AAPCS-VFP and Horizon ABI fixture. The only functions reached
// through arm32_entry.S are synthetic HLE callbacks defined in this file.
#define DM_ARM32_IMPL
#include "hle.h"
#include "arm32.h"
#include <assert.h>
#include <signal.h>
#include <unistd.h>

void arm32_hle_dispatch(uint32_t, arm32_ctx_t *);
void arm32_svc_dispatch(uint32_t, arm32_ctx_t *);
uint64_t arm32_read_cntpct(void);
void *arm32_resolve_slow(arm32_ctx_t *);
uint32_t arm32_fallback_insn(uint32_t, uint32_t, arm32_ctx_t *);
pthread_key_t g_keytlr;

typedef struct {
    const char *name, *host, *sig;
    void *custom;
    int force;
} arm32_bridge_ent;
#include "arm32_bridges_gen.h"

enum { SP = ARM32_STACK_START + 0x3000, BUF = ARM32_STACK_START + 0x5000,
       MOD = ARM32_MOD_START, ROUNDS = 256 };
static uint32_t round_id, waited, clock_waits, resets, native_waits;
static uint64_t trace;

// Normalize offsets before comparing values that include host addresses.
static void note(uint64_t v) { trace = trace * 31 + v; }
static uint64_t norm(uint64_t p) {
    uint64_t off = p - (uintptr_t)g_guest32_base;
    return off < (1ull << 32) ? off : p;
}
static void note_ptr(const void *p) { note(norm((uintptr_t)p)); }
static uint32_t bits(float f) {
    uint32_t word;
    memcpy(&word, &f, 4);
    return word;
}
static uint64_t wide(void) { return 0xa5a5f00d00001234ull + round_id; }
void guest_applet_wait(void) { ++waited; }
void guest_clock_wait(void) { ++clock_waits; }
uint64_t guest_ticks(void) { assert(clock_waits); return wide(); }
void dm_thread_native_wait(int enter) { native_waits += enter ? 1 : -1; }
uint32_t arm32_pop_notification(void) { assert(native_waits == 1); return round_id + 7; }
void feo_sdk_worker_reset(void) { ++resets; }

Result sf_send_sync_request(uint32_t h, uint32_t *m, uint64_t size) {
    note(h); note_ptr(m); note(size);
    return 0xabcd0000 | round_id;
}
uint64_t svc_dispatch(int num, uint64_t *r
#ifdef RUST_HOST
                      , uint64_t site
#endif
) {
#ifdef RUST_HOST
    assert(!site);
#endif
    note(num);
    for (int i = 0; i < 32; ++i) note(norm(r[i]));
    if (num == 6 && r[0] && round_id % 7) {
        const uint64_t values[] = { 0x10000, (uintptr_t)g_guest32_base,
            (uintptr_t)g_guest32_base + 0x400000, (uintptr_t)g_guest32_base + 0x100000020ull };
        *(uint64_t *)r[0] = values[round_id % 4];
    }
    r[0] = (round_id % 7) ? 0 : wide();
    r[1] = (num == 1 || (num == 0x29 && round_id % 2 && round_id % 7 && r[1] != 21))
        ? (uintptr_t)arm32_ptr(BUF + round_id) : wide();
    r[2] = wide() ^ 0x1337;
    return 12;  // the adapter reads the registers, never this return code
}

static uint32_t dispatch(arm32_ctx_t *ctx, const char *name,
                         uint32_t a, uint32_t b, uint32_t c, uint32_t d) {
    const uint32_t addr = arm32_hle_register(name);
    assert(addr == arm32_hle_register(name));
    note(addr);
    ctx->r[0] = a; ctx->r[1] = b; ctx->r[2] = c; ctx->r[3] = d;
    arm32_hle_dispatch((addr - ARM32_HLE_BASE) / 4, ctx);
    note(ctx->r[0]); note(ctx->r[1]);
    return ctx->r[0];
}

#define OPEN "_ZN2nn2fs8OpenFileEPNS0_10FileHandleEPKci"
#define READ "_ZN2nn2fs8ReadFileEPmNS0_10FileHandleElPvm"
#define READ32 "_ZN2nn2fs8ReadFileEPjNS0_10FileHandleExPvj"
#define CLOSE "_ZN2nn2fs9CloseFileENS0_10FileHandleE"
#define FLUSH "_ZN2nn2fs9FlushFileENS0_10FileHandleE"
#define LANGUAGE "_ZN2nn2oe18GetDesiredLanguageEv"
#define WINDOW "_ZN2nn2vi15GetNativeWindowEPPvPNS0_5LayerE"
#define FONT "_ZN2nn2pl13GetSharedFontEPiPNS0_14SharedFontDataEiNS_8settings12LanguageCodeE"
#define FONT_ADDR "_ZN2nn2pl20GetSharedFontAddressENS0_14SharedFontTypeE"
#define FONT_SIZE "_ZN2nn2pl17GetSharedFontSizeENS0_14SharedFontTypeE"
#define FLOAT "_ZN2nn5audio17GetAudioOutVolumeEPKNS0_8AudioOutE"
#define RESOURCE "_ZN2nn6applet23GetAppletResourceUserIdEv"
#define POP "_ZN2nn2oe22PopNotificationMessageEv"

static uint32_t open_handle(uint64_t *out, void *path, int64_t mode) {
    note_ptr(path); note(mode);
    if (out) {
        note(*out);
        *out = round_id % 3 == 0 ? wide() : round_id % 3 == 1 ? 0x40001000 : 72;
    }
    return 9;
}
static uint32_t read_handle(uint64_t *out, uint64_t handle, uint64_t pos, void *dst, uint64_t size) {
    note(handle); note(pos); note_ptr(dst); note(size);
    if (out) { note(*out); *out = wide() + 3; }
    return round_id;
}
static uint32_t flush_handle(uint64_t h) { note(h); return (uint32_t)(h ^ (h >> 32)); }
static void close_handle(uint64_t h) { note(h); }
static float volume(void *p) { note_ptr(p); return round_id * 0.125f - 8.5f; }
static void color(float a, float b, float c, float d) {
    note(bits(a)); note(bits(b)); note(bits(c)); note(bits(d));
}
static void uniform(uint32_t i, float a, float b, float c, float d) {
    note(i); color(a,b,c,d);
}
static void elements(uint64_t a, uint64_t b, uint64_t c, const void *p) {
    note(a); note(b); note(c); note_ptr(p);
}
static void image(uint64_t a, uint64_t b, uint64_t c, uint64_t d, uint64_t e,
                  uint64_t f, uint64_t g, uint64_t h, const void *p) {
    note(a); note(b); note(c); note(d); note(e); note(f); note(g); note(h); note_ptr(p);
}
static void *pointer(int64_t param) { note(param); return arm32_ptr(BUF + round_id); }
static const char *string(uint32_t n) { note(n); return n % 2 ? "hello" : NULL; }
static void nested(uint32_t a, uint32_t b, uint32_t c, uint32_t d, uint32_t e, void *f) {
    note(a); note(b); note(c); note(d); note(e); note_ptr(f);
    assert(arm32_call(arm32_hle_register(POP), 0, 0, 0, 0) == round_id+7);
}
static void source(uint32_t shader, int n, const char **strings, const int *lens) {
    note(shader); note(n); note_ptr(lens);
    for (int i = 0; i < n; ++i) note_ptr(strings[i]);
}
static uint32_t config(void *display, const int *attr, void **out, int n, int *count) {
    note_ptr(display); note_ptr(attr); note(n);
    if (count) *count = n + 1;
    if (out) for (int i = 0; i < n; ++i) out[i] = (void *)(uintptr_t)(wide() + i);
    return round_id % 3 != 0;
}
static uint32_t win(void **out, void *layer) {
    note_ptr(layer); *out = (void *)(uintptr_t)wide(); return 0;
}
static void *surface(void *display, void *cfg, void *window, const int *attr) {
    note_ptr(display); note_ptr(cfg); note_ptr(window); note_ptr(attr); return (void *)0x12345678;
}
static void native_window(void *p, void *w) { note_ptr(p); note_ptr(w); }
static void textures(void *p, int n, void **tex) {
    note_ptr(p); note(n);
    if (tex) for (int i = 0; i < n; ++i) note_ptr(tex[i]);
}
static void targets(void *p, int n, void **tex, void **views, void *depth, void *dv) {
    textures(p,n,tex); textures(p,n,views); note_ptr(depth); note_ptr(dv);
}
static uint8_t shaders(void *p, int n, const uint64_t *data) {
    note_ptr(p); note(n);
    for (int i = 0; i < n; ++i) { note(data[2*i]); note(norm(data[2*i+1])); }
    return 0xab;
}
static unsigned shaders_ext(void *p, int n, const uint64_t *data) {
    note_ptr(p); note(n);
    for (int i = 0; i < n; ++i) {
        note(data[3*i]); note(norm(data[3*i+1])); note(norm(data[3*i+2]));
    }
    return 0xcafe;
}
static unsigned mappings(void *p, int n, const uint64_t *data) {
    note_ptr(p); note(n);
    if (data) for (int i = 0; i < n*5; ++i) note(norm(data[i]));
    return 0xf00d;
}
static void callback(void *p, void (*cb)(void *,int,size_t,void *)) {
    note_ptr(p); note(cb != NULL);
    if (cb) cb(p, -12, 0x100000041ull, arm32_ptr(BUF + 12));
}
static unsigned char font_data[4096];
struct font { uint32_t type, pad; const void *data; size_t size; };
static unsigned fonts(int *count, struct font *out, int n, uint64_t lang) {
    note(lang); note(n);
    if (count) *count = n + 1;
    for (int i = 0; i < n; ++i) out[i] = (struct font){i,0,font_data + i*64,64};
    return 1;
}
static const void *font_addr(int i) { return font_data + i*64; }
static uint32_t font_size(int i) { note(i); return 64; }

static void *lookup(const void *device, const char *name) {
    assert(!device);
    return !strcmp(name, "nvnWindowBuilderSetTextures") ? textures : NULL;
}
static void *boot(const char *name) {
    assert(!strcmp(name, "nvnDeviceGetProcAddress")); return lookup;
}

DM_REGISTER("swforce", hle_force_ent, force[], {
    {OPEN, open_handle, "test"}, {READ, read_handle, "test"}, {CLOSE, close_handle, "test"},
    {FLUSH, flush_handle, "test"}, {LANGUAGE, wide, "test"}, {FLOAT, volume, "test"},
    {RESOURCE, wide, "test"}, {WINDOW, win, "test"}, {FONT, fonts, "test"},
    {FONT_ADDR, font_addr, "test"}, {FONT_SIZE, font_size, "test"},
    {"glGetString", NULL, "alias", "unused"}, {"glClearColor", color, "test"}
});
DM_REGISTER("swhle", hle_ent, imports[], {
    {"glGetString", string}, {"glClearColor", abort}, {"glUniform4f", uniform},
    {"glDrawElements", elements}, {"glTexImage2D", image}, {"glVertexAttribPointer", nested},
    {"glShaderSource", source}, {"eglChooseConfig", config}, {"eglCreateWindowSurface", surface},
    {"nvnWindowBuilderSetNativeWindow", native_window}, {"nvnBootstrapLoader", boot},
    {"nvnProgramSetShaders", shaders}, {"nvnProgramSetShadersExt", shaders_ext},
    {"nvnMemoryPoolMapVirtual", mappings}, {"nvnCommandBufferSetRenderTargets", targets},
    {"nvnCommandBufferSetMemoryCallback", callback},
    {"_ZN2nn10streamplay21GetNativeWindowHandleENS0_7GuestIdE", pointer},
    {"unbridged", abort}
});

static void check_modules(arm32_ctx_t *ctx) {
    static uint32_t table[256 + 512];
    static uint8_t code[256];
    static arm32_mod_desc_t desc = {MOD,1024,code,table,"fixture",1024,256};
    static arm32_mod_desc_t end = {.guest_base=0xffff0000, .text_size=0x10001};
    arm32_register_module(NULL);
    arm32_register_module(&desc);
    arm32_register_module(&end);
    assert(g_arm32_mod_dir[0xffff] == &end);
    for (unsigned i = 0; i < 256; ++i) {
        table[256+2*i] = 4*i+1;
        table[257+2*i] = 255-i;
    }
    for (unsigned i = 0; i < 256; ++i) {
        ctx->r[15] = MOD + 4*i + 1;
        assert(arm32_resolve_slow(ctx) == code + 255-i);
    }
}

static void services(arm32_ctx_t *ctx) {
    const uint32_t selectors[] = {2,4,12,14,19,21};
    for (unsigned num = 1; num <= 0x48; ++num) {
        uint32_t *r = ctx->r;
        uint64_t *mi = arm32_ptr(BUF);
        *mi = 0;
        r[0] = num == 6 ? BUF : 0x80000000u + round_id;
        r[1] = num == 0x29 ? selectors[(round_id/2)%6] : (round_id % 3 ? BUF+8 : 0);
        r[2] = round_id % 2 ? 4 : 0xf0000123;
        r[3] = 0x80000011u + round_id;
        r[4] = 0xfffffffeu - round_id;
        r[13] = SP; r[14] = MOD; r[15] = MOD+4;
        uint32_t before = waited;
        arm32_svc_dispatch(num, ctx);
        assert(waited == before+1);
        for (int k = 0; k < 16; ++k) note(ctx->r[k]);
        note(norm(*mi));
    }
    assert(arm32_read_cntpct() == wide());
    assert(clock_waits == round_id+1);
}

static void bridge_round(arm32_ctx_t *ctx) {
    uint32_t *buf = arm32_ptr(BUF), *sp = arm32_ptr(SP);
    unsigned n = round_id % 79 - 3;
    for (unsigned i = 0; i < 1024; ++i) buf[i] = (i % 5) ? BUF+i*4 : 0;
    for (unsigned i = 0; i < 12; ++i) sp[i] = BUF+round_id+i*4;
    uint32_t ret = dispatch(ctx, OPEN, BUF, BUF+4, 0x80000000u+round_id, 0);
    assert(ret == 9);
    const uint32_t token = *buf;
    note(token);
    dispatch(ctx, READ32, round_id % 5 ? BUF+4 : 0, token, 0x1234, 0x5678);
    note(buf[1]);
    dispatch(ctx, FLUSH, token,0,0,0);
    dispatch(ctx, CLOSE, token,0,0,0);
    dispatch(ctx, FLUSH, token,0,0,0);
    dispatch(ctx, RESOURCE, 0,0,0,0);
    assert(ctx->r[0] == (uint32_t)wide() && ctx->r[1] == wide() >> 32);
    dispatch(ctx, LANGUAGE, BUF,0,0,0);
    assert(*(uint64_t *)buf == wide());
    dispatch(ctx, "_ZN2nn10streamplay21GetNativeWindowHandleENS0_7GuestIdE", -11,0,0,0);
    assert(ctx->r[0] == BUF+round_id);
    dispatch(ctx, FLOAT, BUF,0,0,0);
    assert(!memcmp(ctx->v, &(float){round_id * 0.125f - 8.5f}, 4));
    for (int i = 0; i < 4; ++i) memcpy(ctx->v+i*4, &(float){(int)round_id+i-21.25f}, 4);
    dispatch(ctx, "glClearColor", 0,0,0,0);
    dispatch(ctx, "glUniform4f", n,0,0,0);
    dispatch(ctx, "glDrawElements", n,3,5,round_id % 2 ? BUF : 4);
    dispatch(ctx, "glTexImage2D", n,3,5,17);
    ret = dispatch(ctx, "glGetString", n,0,0,0);
    if (n % 2) assert(!strcmp(arm32_ptr(ret), "hello")); else assert(!ret);
    dispatch(ctx, "glShaderSource", n,n,BUF+32,BUF+256);
    *sp = BUF;
    dispatch(ctx, "eglChooseConfig", 1,BUF+4,BUF+16,n);
    for (int i = 0; i < 36; ++i) note(buf[i]);
    dispatch(ctx, WINDOW, BUF,BUF+128,0,0);
    dispatch(ctx, "eglCreateWindowSurface", 1,2,*buf,BUF);
    dispatch(ctx, "nvnWindowBuilderSetNativeWindow", BUF+40,*buf,0,0);
    dispatch(ctx, "nvnWindowBuilderSetTextures", BUF,n,BUF+256,0);
    dispatch(ctx, "nvnProgramSetShaders", BUF,n,BUF+256,0);
    dispatch(ctx, "nvnProgramSetShadersExt", BUF,n,BUF+256,0);
    dispatch(ctx, "nvnMemoryPoolMapVirtual", BUF,n,BUF+256,0);
    dispatch(ctx, "nvnCommandBufferSetRenderTargets", BUF,n,BUF+256,round_id%3 ? BUF+128 : 0);
    dispatch(ctx, "nvnCommandBufferSetMemoryCallback", BUF,arm32_hle_register(POP),0,0);
    dispatch(ctx, "nvnCommandBufferSetMemoryCallback", BUF,0,0,0);
    dispatch(ctx, FONT, BUF,BUF+16,n,0);
    for (int i = 0; i < 52; ++i) note(buf[i]);
    ret = dispatch(ctx, FONT_ADDR, round_id%18,0,0,0);
    assert(!memcmp(arm32_ptr(ret), font_data+(round_id%18)*64, 64));
    uint32_t name = arm32_dup_str("glClearColor");
    dispatch(ctx, "eglGetProcAddress", name,0,0,0);
    dispatch(ctx, "nvnBootstrapLoader", name,0,0,0);
    dispatch(ctx, "nvnDeviceGetProcAddress", 0,name,0,0);
    dispatch(ctx, "glDebugMessageCallback", 333,0,0,0);
    dispatch(ctx, "nvnDeviceInstallDebugCallback", 123,0,0,0);
    dispatch(ctx, "unbridged", 1,2,3,4);
    dispatch(ctx, "unknown", 1,2,3,4);
    uint32_t entry = arm32_hle_register("glVertexAttribPointer");
    arm32_ctx_t saved = *ctx;
    arm32_call6(entry,n,2,3,4,5,6);
    assert(!memcmp(ctx->r, saved.r, sizeof saved.r));
    assert(!memcmp(ctx->v, saved.v, sizeof saved.v));
    assert(ctx->nzcv == saved.nzcv && ctx->fpscr == saved.fpscr);
    assert(!native_waits);
    arm32_call_ctx(ctx,arm32_hle_register(POP));
    assert(ctx->r[14] == saved.r[14] && ctx->r[0] == round_id+7);
}

static void expected_abort(int sig) { _exit(sig == SIGABRT ? 86 : 87); }
int main(int argc, char **argv) {
    assert(!pthread_key_create(&g_keytlr, NULL));
    signal(SIGABRT,expected_abort);
    if (argc == 2 && !strcmp(argv[1],"early")) arm32_call(0,0,0,0,0);
    arm32_runtime_init(); arm32_runtime_init(); g_is_arm32 = 1;
    uint32_t tlr[512] = {0};
    tlr[0x110/4] = 0x42;
    assert(!pthread_setspecific(g_keytlr, tlr));
    arm32_thread_init(SP);
    arm32_ctx_t *ctx = arm32_thread_ctx();
    assert(ctx->tls32 == ARM32_TLS_START && ctx->guest_base == g_guest32_base);
    assert(ctx->mod_dir == g_arm32_mod_dir && ctx->svc_tramp == arm32_svc_trampoline);
    assert(*(uint32_t *)arm32_ptr(ctx->tls32+0x2f0) == 0x42);
    assert(!arm32_dup_str(NULL));
    check_modules(ctx);
    if (argc == 2) {
        if (!strcmp(argv[1],"slot")) arm32_hle_dispatch(0,ctx);
        if (!strcmp(argv[1],"pool")) arm32_alloc_aux(SIZE_MAX,8);
        if (!strcmp(argv[1],"trap")) arm32_fallback_insn(MOD,0xe7ffdefe,ctx);
        if (!strcmp(argv[1],"insn")) arm32_fallback_insn(MOD,0x1234,ctx);
        if (!strcmp(argv[1],"branch")) {ctx->r[15]=MOD; arm32_resolve_slow(ctx);}
        return 2;
    }
    assert(g_ngen_bridges > 2000);
    for (size_t i = 0; i < g_ngen_bridges; ++i) {
        const char *name = g_gen_bridges[i].name;
        assert(arm32_hle_implements(name));
        note(arm32_hle_is_forced(name));
    }
    assert(!arm32_hle_implements("unknown") && arm32_hle_implements("unbridged"));
    assert(arm32_hle_is_forced(READ32) && arm32_hle_is_forced(POP));
    memset(arm32_ptr(SP), 0, 1024);
    *(uint32_t *)arm32_ptr(SP+64) = MOD+8;
    for (int i = 0; i < sizeof font_data; ++i) font_data[i] = i;
    for (round_id = 0; round_id < ROUNDS; ++round_id) {
        arm32_thread_init(SP);
        assert(ctx == arm32_thread_ctx() && ctx->tls32 == ARM32_TLS_START);
        unsigned align = 1u << (round_id % 13);
        uint32_t at = arm32_alloc_aux(round_id*29,align);
        assert(!(at & (align-1)));
        note(at);
        char s[64];
        snprintf(s,sizeof s,"synthetic-%u",round_id);
        note(arm32_dup_str(s)); note(arm32_dup_str(s));
        services(ctx);
        bridge_round(ctx);
        printf("%u %llx\n", round_id, trace);
    }
    arm32_teardown();
    assert(!g_guest32_base && !g_is_arm32 && !g_arm32_mod_dir[MOD>>16]);
#ifdef RUST_HOST
    assert(resets == 1 && !pthread_getspecific(g_keytlr));
#else
    assert(!pthread_setspecific(g_keytlr,NULL));
#endif
    // Repeated sessions retire the previous mapping, auxiliary strings,
    // opaque-handle table, TLS pool and every published import slot.
    for (unsigned i = 0; i < ROUNDS; ++i) {
        arm32_runtime_init();
        arm32_thread_init(SP);
        assert(arm32_thread_ctx()->tls32 == ARM32_TLS_START);
        assert(arm32_alloc_aux(8+i,4) == ARM32_AUX_START);
        assert(arm32_hle_register(POP) == ARM32_HLE_BASE+4);
        assert(arm32_dup_str("again") == ARM32_AUX_START + ((11+i)&~3u));
        assert(arm32_call(arm32_hle_register(OPEN), BUF,BUF+4,0,0) == 9);
        assert(*(uint32_t *)arm32_ptr(BUF) == 0x40000010);
        arm32_teardown();
#ifdef RUST_HOST
        assert(resets == i+2 && !pthread_getspecific(g_keytlr));
#else
        assert(!pthread_setspecific(g_keytlr,NULL));
#endif
    }
    pthread_key_delete(g_keytlr);
    printf("ARM32 matched %zu generated names, %u synthetic rounds of 72 SVCs and ABI calls, and 256 restarts\n",
           g_ngen_bridges, ROUNDS);
    return 0;
}
