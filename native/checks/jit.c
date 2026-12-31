// Differential service fixture. Plugin entry points are plain host mocks.
// The only OS mapping allowed here is read-only file data for jit.out.
#include "hle.h"
#include <assert.h>
#include <CommonCrypto/CommonDigest.h>
#include <libkern/OSCacheControl.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <signal.h>
#include <dirent.h>

enum { UNIT = 2 << 20, TRIALS = 256 };
static uint8_t code[UNIT], data[UNIT], *work, input[(1 << 20) + 1], plugin[512], output[96];
static uint64_t ticks, raw[5];
static unsigned round_id, phase, flushed, loads, unloaded, served, permission, failure;
static uintptr_t caller_stack;
static module_t modules[2];
module_t *g_mod = modules;
int g_nmod = 2;

void *mock_mmap(void *p, size_t size, int prot, int flags, int fd, off_t off) {
    assert(!off);
    if (fd >= 0) {
        assert(!p && prot == PROT_READ && flags == MAP_PRIVATE);
        return mmap(p, size, prot, flags, fd, 0);
    }
    assert(fd == -1);
    if (p) {
        assert(served && p == code && size == 0x4000 && flags == (MAP_ANON | MAP_PRIVATE | MAP_FIXED) && prot == 3);
        return code;
    }
    assert(size == UNIT);
    if (prot == 7) {
        assert(!served && flags == (MAP_PRIVATE | MAP_ANON | MAP_JIT));
        return failure == 4 ? MAP_FAILED : code;
    }
    assert(prot == 3 && flags == (MAP_PRIVATE | MAP_ANON));
    return failure == 5 ? MAP_FAILED : data;
}
int mock_mprotect(void *p, size_t count, int prot) {
    assert(served && p == code && count == 0x4000 && prot == 5);
    return 0;
}
int mock_munmap(void *p, size_t count) {
    assert(count == UNIT && (p == data || (!served && p == code)));
    assert(served || unloaded == loads);

    return 0;
}
void mock_arc4random_buf(void *buf, size_t count) {
    assert(count == 8);
    memset(buf, 0x42, 8);
}
void mock_pthread_jit_write_protect_np(int enabled) {
    assert(!served && (unsigned)enabled == permission);
    permission ^= 1;
}
void mock_sys_icache_invalidate(void *p, size_t count) {
    assert(!permission && count && (uint8_t *)p >= code && (uint8_t *)p + count <= code + UNIT);
    if (served) assert(p == code && count == 0x4000 && code[0] == 0xac);
    ++flushed;
}

#define mmap mock_mmap
#define mprotect mock_mprotect
#define munmap mock_munmap
#define arc4random_buf mock_arc4random_buf
#define pthread_jit_write_protect_np mock_pthread_jit_write_protect_np
#define sys_icache_invalidate mock_sys_icache_invalidate
#include "hle_jit.c"

_Static_assert(sizeof(module_t) == 2616 && _Alignof(module_t) == 8 && offsetof(module_t, name) == 0, "module");
_Static_assert(offsetof(module_t, base) == 24 && offsetof(module_t, size) == 32 &&
               offsetof(module_t, patch_off) == 2272 && offsetof(module_t, init) == 2424 &&
               offsetof(module_t, fini) == 2448, "module fields");
_Static_assert(sizeof(jit_info) == 32 && sizeof(jit_range) == 16 && sizeof(jit_config) == 80 &&
               offsetof(jit_env, cfg) == 40 && offsetof(jit_env, rx) == 8, "handle prefix");

extern const hle_force_ent feo_jit_services[7];
#define ORIGINAL(name) &hle_force_h_jit_##name
static const hle_force_ent *original[] = {ORIGINAL(Initialize), ORIGINAL(Finalize), ORIGINAL(Create),
    ORIGINAL(Destroy), ORIGINAL(Info), ORIGINAL(Control), ORIGINAL(Generate)};
static hle_force_ent entries[7];
#define USE(i, name) ((__typeof__(&h_jit_##name))entries[i].fn)
static jit_config *prepared;
static void *(*lookup)(const char *);
static jit_range in_code, in_data;
static size_t input_size, data_size, out_size;
static uint64_t command;
static uint8_t expected_id[32];
static uintptr_t sp(void) {
    uintptr_t result;
    __asm__ volatile("mov %0, sp" : "=r"(result));
    return result;
}
int dm_guest_as_contains(uintptr_t a) {
    return a == 0x76543210 || ((round_id & 1) && a - caller_stack + 65536 < 131072);
}
uint64_t now_ns(void) { return ticks += 78751; }
module_t *module_of(const void *p) {
    return (uintptr_t)p - (uintptr_t)plugin < sizeof plugin ? modules : NULL;
}
const char *dm_jit_serve_dir(void) { return served ? "." : NULL; }
uint8_t *dm_jit_layout_base(void) { return code; }
module_t *nro_find(const uint8_t id[32]) {
    assert(!memcmp(id, expected_id, 32));
    return failure == 3 ? NULL : modules;
}
void nro_load_alone(module_t *m) { assert(!served && m == modules && !phase); phase = 1; ++loads; }
void nro_unload_alone(module_t *m) { assert(m == modules && phase == 8); phase = 0; ++unloaded; }
static void init(void) { assert(phase == 1); phase = 2; }
static void fini(void) { assert(phase == 7); phase = 8; }
static uint64_t version(void) { assert(phase == 2); phase = 3; return failure == 7 ? 9 : 1; }
static void basic(void *p) {
    assert(phase == 3);
    phase = 4;
    lookup = p;
    assert(lookup("memcpy") && lookup("memmove") && lookup("memset"));
    assert(lookup("PanicForPlugin") && lookup("_ZN2nn4diag6detail9AbortImplEPKcS3_S3_i") &&
           lookup("_ZN2nn6detail21UnexpectedDefaultImplEPKcS2_i"));
    assert(!lookup(NULL) && !lookup("unspecified"));
}
static void diagnostics(uint32_t n, void **p) {
    assert((phase == 4 || (round_id & 2)) && !n && *p && (!lookup || *p == lookup));
    phase = 5;
}
static void configure(uint32_t *p) { assert((phase == 5 || (round_id & 4)) && !*p); *p = 100; phase = 6; }
static void ready(jit_config *cfg) {
    assert(phase == 6 && (!(round_id & 1) || dm_guest_as_contains(sp())));
    assert(cfg->user_rx.offset == (uintptr_t)code && cfg->user_rx.size == UNIT);
    assert(cfg->user_ro.offset == (uintptr_t)data && cfg->user_ro.size == UNIT);
    assert(!memcmp(&cfg->user_rx, &cfg->sys_rx, 32));
    assert(cfg->tmem.offset == (uintptr_t)(work + 2 * UNIT) && cfg->tmem.size == UNIT);
    phase = 7;
    prepared = cfg;
}
static uint64_t control(int *ret, jit_config *cfg, uint64_t cmd, const void *in, size_t n, void *out, size_t len) {
    assert(!permission && phase == 7 && cfg == prepared && *ret == -1 && cmd == command);
    assert(in == input && n == input_size && out == output && len == out_size);
    *ret = 101 - (int)round_id;
    return failure == 9;
}
static uint64_t generate(int *ret, jit_range *co, jit_range *ro, jit_config *cfg, uint64_t cmd,
                         const void *in, size_t n, const jit_range *ci, const jit_range *ri, const void *d,
                         size_t len, void *out, size_t cap) {
    assert(phase == 7 && permission && cfg == prepared && *ret == -1 && cmd == command);
    assert(ci == &in_code && ri == &in_data && in == input && n == input_size && out == output && cap == out_size);
    assert(!co->size && !ro->size && !co->offset && !ro->offset && len == data_size);
    uint8_t padded[32] = {0};
    memcpy(padded, raw, len > 32 ? 32 : len);
    assert(!memcmp(d, padded, 32));
    *co = (jit_range){ci->offset, round_id % 27};
    *ro = (jit_range){ri->offset, round_id % 31};
    memset(code + co->offset, round_id, co->size);
    memset(data + ro->offset, 3 * round_id, ro->size);
    memset(out, 7 * round_id, cap);
    *ret = round_id % 13 ? 0 : -123;
    if (failure == 11) { *ret = 0; co->offset = UNIT; co->size = 1; }
    return failure == 10;
}
void *module_sym(module_t *m, const char *name) {
    assert(m == modules && phase == 1);
    if (!strcmp(name,"nnjitpluginGetVersion")) return version;
    if (!strcmp(name,"nnjitpluginResolveBasicSymbols")) return round_id & 2 ? NULL : basic;
    if (!strcmp(name,"nnjitpluginSetupDiagnostics")) return round_id & 4 ? NULL : diagnostics;
    if (!strcmp(name,"nnjitpluginConfigure")) return failure == 6 ? NULL : configure;
    if (!strcmp(name,"nnjitpluginOnPrepared")) return ready;
    if (!strcmp(name,"nnjitpluginGenerateCode")) return generate;
    assert(!strcmp(name,"nnjitpluginControl"));
    return failure == 8 ? NULL : control;
}

static void configure_trial(unsigned i) {
    round_id = i;
    in_code = (jit_range){8 * i, 0x300 + i};
    in_data = (jit_range){1024 + 7 * i, 0x502 + i};
    command = i % 11 == 10 ? UINT64_MAX : i % 11;
    input_size = i == 255 ? sizeof input : i == 254 ? sizeof input - 1 : i;
    data_size = i % sizeof raw;
    out_size = served ? sizeof output : i % sizeof output;
    memset(output, 0x67, sizeof output);
    memset(data + in_data.offset, 0, 64);
    raw[0] = 0xdd000000u + i;
    raw[1] = in_code.offset;
    raw[2] = (uintptr_t)input + i / 2;
    const uintptr_t map[] = {(uintptr_t)code, (uintptr_t)data + 321, (uintptr_t)work + 2*UNIT,
                             0x76543210, (uintptr_t)plugin + 1, 0xbcdd, UINT64_MAX};
    raw[3] = map[i % 7];
}
static jit_env *open_env(void) {
    uint64_t sizes[] = {UNIT, UNIT};
    uint32_t len = (round_id % 2) ? 0x500 : 0x90 + round_id;
    memcpy(plugin + 16, "NRO0", 4);
    memcpy(plugin + 24, &len, 4);
    CC_SHA256(plugin, len > sizeof plugin ? sizeof plugin : len, expected_id);
    uint64_t buffers[] = {0, 0, 0, 0, UNIT};
    int offset = (round_id & 1) * 2;
    buffers[offset] = (uintptr_t)plugin;
    buffers[offset + 1] = failure == 2 ? 75 : sizeof plugin;
    void *e = NULL;
    lookup = NULL;
    assert(!USE(2, Create)(&e, sizes, buffers, work + (failure == 1), UNIT * 3));
    assert(e);
    jit_info info = USE(4, Info)(e);
    assert(!memcmp(&info, (uint8_t *)e + 8, 32) && info.rx == (uintptr_t)code && info.ro == (uintptr_t)data &&
           info.rx_size == UNIT && info.ro_size == UNIT && !*(uintptr_t *)e);
    return e;
}
typedef struct {
    int control, generate;
    jit_range code, ro;
    uint8_t bytes[96], memory[40];
    unsigned flushes;
} Observation;
static Observation expected[2][TRIALS + 64];
static void request(jit_env *env, unsigned side, unsigned index) {
    Observation result = {0};
    result.control = USE(5, Control)(env, command, input, input_size, output, out_size);
    if (failure == 12) ((void (*)(const char *))lookup("PanicForPlugin"))(NULL);
    if (failure == 13) ((void (*)(const char *, const char *, const char *, int))lookup("_ZN2nn4diag6detail9AbortImplEPKcS3_S3_i"))("x", NULL, "test", 4);
    if (failure == 14) ((void (*)(const char *, const char *, int))lookup("_ZN2nn6detail21UnexpectedDefaultImplEPKcS2_i"))(NULL, NULL, -7);
    result.generate = USE(6, Generate)(round_id % 17 ? &result.code : NULL, round_id % 19 ? &result.ro : NULL,
        env, command, input, input_size, &in_code, &in_data, raw, data_size, output, out_size);
    memcpy(result.bytes, output, sizeof output);
    memcpy(result.memory, data + in_data.offset, sizeof result.memory);
    result.flushes = flushed;
    if (!side) expected[served][index] = result;
    else assert(!memcmp(&result, &expected[served][index], sizeof result));
}

static void make_image(void) {
    FILE *f = fopen("jit.tsv", "w"), *g = fopen("jit.out", "wb"), *img = fopen("jit.img", "wb");
    assert(f && g && img);
    fprintf(f, "layout\t0x200000\t200000\t4000\nmod\tmock\t1000\t200\t0\n");
    fprintf(f, "outcode\t4\t4\t0\t14\n");
    char mask[65];
    for (int k = 0; k < 32; ++k) g_keydata[4][k] = k % 3 ? 0 : 255;
    g_keydata_set[4] = 1;
    hex_enc(mask, g_keydata[4], 32);
    fprintf(f, "keydata\t4\t%s\n", mask);
    memset(code, 0xac, 0x4000);
    assert(fwrite(code, 1, 0x4000, img) == 0x4000);
    memset(code, 0, 0x4000);
    jit_env fake = {.rx = (uintptr_t)code, .rx_size = UNIT, .ro = (uintptr_t)data, .ro_size = UNIT,
                   .cfg.tmem = {(uintptr_t)work + 2 * UNIT, UNIT}};
    g_jit_env = &fake;
    for (unsigned i = 0; i < TRIALS; ++i) {
        if (i % 17 == 0) continue;
        configure_trial(i);
        uint8_t id[32], d[32] = {0};
        char key[33];
        memcpy(d, raw, data_size < 32 ? data_size : 32);
        in_sha(input, input_size, id);
        jit_key(key, command, &in_code, input, input_size, d, data_size, id);
        unsigned size = i % 31, n = i % 7;
        uint32_t bytes[16];
        memset(bytes, i, sizeof bytes);
        bytes[0] = n;
        unsigned code_at = (unsigned)in_code.offset + (command == 4 ? i : 0);
        fprintf(f, "req\t%s\t%llu\t%#x\t%x\t%llx\t%x\t%d\t%lx\t40\t%s\n",
                key, (unsigned long long)command, code_at, i % 23, (unsigned long long)in_data.offset, size,
                (int)i - 100, ftell(g), i & 1 ? "1b=jit_rx+8,2d=mock+0xff" : "-");
        assert(fwrite(bytes, 1, size, g) == size && fwrite(bytes, 1, sizeof bytes, g) == sizeof bytes);
    }
    g_jit_env = NULL;
    assert(!fclose(f) && !fclose(g) && !fclose(img));
}

static void on_abort(int signo) { _exit(signo == SIGABRT ? 83 : 84); }
static void check_failure(unsigned which) {
    fflush(NULL);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        failure = which;
        signal(SIGABRT, on_abort);
        configure_trial(which > 14 ? 4 : 0);
        jit_env *env = open_env();
        if (which == 15) out_size = 1;
        if (which == 16) in_code.offset = 800;
        request(env, 0, 0);
        _exit(1);
    }
    int status;
    assert(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 83);
}

// strlcpy in the reference leaves the unused tail of each name undefined.
// Exclude only those bytes from the binary capture comparison.
static void normalize_names(void) {
    DIR *dir = opendir(".");
    assert(dir);
    struct dirent *item;
    unsigned files = 0;
    while ((item = readdir(dir))) {
        if (!strstr(item->d_name, ".jit")) continue;
        assert(strlen(item->d_name) == 36);
        FILE *f = fopen(item->d_name, "r+b");
        uint32_t count;
        assert(f && !fseek(f, 180, SEEK_SET) && fread(&count, 4, 1, f) && count == 6);
        for (unsigned i = 0; i < count; ++i) {
            char name[16];
            assert(!fseek(f, 184 + 40*i, SEEK_SET) && fread(name, 16, 1, f));
            size_t n = strnlen(name, 16);
            assert(n < 16);
            memset(name+n, 0, 16-n);
            assert(!fseek(f, 184 + 40*i, SEEK_SET) && fwrite(name, 16, 1, f));
        }
        assert(!fclose(f));
        ++files;
    }
    assert(files == TRIALS && !closedir(dir));
}

int jit_compare(void) {
    unsigned long length;
    assert(getsectiondata(DM_HOST_IMAGE, "__DATA", "swforce", &length) && length == sizeof(entries) * 2);
    caller_stack = sp();
    assert(!posix_memalign((void **)&work, UNIT, 3 * UNIT));
    strcpy(modules[0].name, "mock");
    modules[0].base = plugin;
    modules[0].size = sizeof plugin;
    modules[0].patch_off = -16384;
    modules[0].init = (uintptr_t)init - (uintptr_t)plugin;
    modules[0].fini = (uintptr_t)fini - (uintptr_t)plugin;
    strcpy(modules[1].name, "auxiliary");
    modules[1].base = input;
    modules[1].size = sizeof input;
    modules[1].patch_off = 4096;
    for (unsigned i = 0; i < sizeof input; ++i) input[i] = 43 * i;
    for (unsigned side = 0; side < 2; ++side) {
        assert(freopen(side ? "rust.log" : "ref.log", "w", stderr));
        assert(!chdir(side ? "rust" : "ref"));
        for (int i = 0; i < 7; ++i) {
            entries[i] = side ? feo_jit_services[i] : *original[i];
            assert(entries[i].fn && !entries[i].to && !strcmp(entries[i].name, original[i]->name));
            assert(!strcmp(entries[i].why, original[i]->why));
        }
        served = flushed = 0;
        ticks = 0;
        assert(!USE(0, Initialize)());
        USE(3, Destroy)(NULL);
        for (unsigned i = 1; i <= 14; ++i) check_failure(i);
        for (unsigned i = 0; i < TRIALS; ++i) {
            configure_trial(i);
            jit_env *env = open_env();
            request(env, side, i);
            if (i == 22) {
                for (unsigned j = 0; j < 64; ++j) request(env, side, TRIALS + j);
            }
            USE(3, Destroy)(env);
            assert(!phase && loads == unloaded && !permission);
        }
        normalize_names();
        served = 1;
        make_image();
        check_failure(15);
        check_failure(16);
        jit_env *env = open_env();
        for (unsigned i = 0; i < TRIALS; ++i) {
            configure_trial(i);
            request(env, side, i);
        }
        USE(3, Destroy)(env);
        USE(1, Finalize)();
        assert(!chdir(".."));
    }
    free(work);
    return 0;
}
