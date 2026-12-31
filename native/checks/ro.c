// Compare both sets of Mach-O registrations in one process so pointers,
// return PCs and diagnostic output can be compared without normalization.
#include "hle_ro.c"
#include <assert.h>
#include <sys/wait.h>
#include <signal.h>

_Static_assert(sizeof(module_t) == 2616 && _Alignof(module_t) == 8, "module layout");
_Static_assert(offsetof(module_t, name) == 0 && offsetof(module_t, base) == 24 &&
               offsetof(module_t, guest_size) == 40 && offsetof(module_t, init) == 2424 &&
               offsetof(module_t, fini) == 2448 && offsetof(module_t, nro) == 2456 &&
               offsetof(module_t, loaded) == 2460 && offsetof(module_t, nro_size) == 2500, "module fields");
_Static_assert(sizeof(ro_module) == 32 && offsetof(ro_module, state) == 8 &&
               offsetof(ro_module, image) == 16 && offsetof(ro_module, buffer) == 24, "guest handle");

extern const hle_force_ent feo_ro_services[13];
extern const hle_ent feo_eos_services[1];
#define ORIGINAL(method) &hle_force_h_ro_##method
static const hle_force_ent *original[] = {
    ORIGINAL(Initialize), ORIGINAL(GetModuleAddressRange), ORIGINAL(LookupModuleSymbolAtBase),
    ORIGINAL(LookupSymbol), ORIGINAL(LookupNextSymbol), ORIGINAL(LookupModuleSymbol),
    ORIGINAL(GetBufferSize), ORIGINAL(LoadModule), ORIGINAL(LoadModule2), ORIGINAL(Finalize),
    ORIGINAL(UnloadModule), ORIGINAL(RegisterModuleInfo), ORIGINAL(UnregisterModuleInfo)
};
#define USE(n, method) ((__typeof__(&h_ro_##method))table[n].fn)
static hle_force_ent table[13];

static module_t modules[17], *selected;
module_t *g_mod = modules;
int g_nmod = 17;
static _Alignas(8) uint8_t data[1024], record[2048], buffer[32];
static ro_module handle;
static int scenario;
static uintptr_t stack;
static int switching;
typedef struct {
    uintptr_t pc, base, size, address, global, next, local, bytes;
    ro_module loaded, unloaded;
    unsigned init, fini, loads, unloads, connections, fallback, refused;
    unsigned range, exact, lookup, after, single, bss, registration, load, duplicate, eos, optional;
} Outcome;
static Outcome out, expected[512];

int dm_guest_as_contains(uintptr_t address) {
    return switching && address - stack + (64 << 10) < (128 << 10);
}
static uintptr_t sp(void) {
    uintptr_t value;
    __asm__ volatile("mov %0, sp" : "=r"(value));
    return value;
}
void dm_thread_service_connect(void) {
    assert(!dm_guest_as_contains(sp()));
    ++out.connections;
}
module_t *module_of(const void *p) { return p ? selected : NULL; }
void *guest_module_sym(uintptr_t base, const char *name) {
    return base == (uintptr_t)data && !strcmp(name, "symbol") ? data + 1 : NULL;
}
void *guest_lookup_symbol(const char *name) {
    return !strcmp(name, "symbol") || !strcmp(name, "vkGuest") ? data + 2 : NULL;
}
void *guest_next_sym(const void *caller, const char *name) {
    assert(!dm_guest_as_contains(sp()));
    out.pc = (uintptr_t)caller;
    return !strcmp(name, "symbol") ? data + 3 : NULL;
}
void *module_sym(module_t *m, const char *name) {
    assert(m == selected && m->loaded && m->nro);
    return !strcmp(name, "symbol") ? data + 4 : NULL;
}
int hle_implements(const char *name) {
    assert(!strncmp(name, "vk", 2));
    return !strcmp(name, "vkHost");
}
uint64_t resolve_import(module_t *m, const char *name) {
    assert(!m && !strcmp(name, "vkHost"));
    ++out.fallback;
    return (uintptr_t)(data + 5);
}
int nro_refused(const uint8_t id[32]) {
    ++out.refused;
    if ((uintptr_t)id - (uintptr_t)record < sizeof record) return id[0] == 1;
    assert(!memcmp(id, selected->sha256, 32));
    return scenario == 1;
}
module_t *nro_find(const uint8_t id[32]) {
    assert(!memcmp(id, selected->sha256, 32));
    return scenario == 2 ? NULL : selected;
}
void nro_load(module_t *m) {
    assert(m == selected && !m->loaded && !out.init);
    ++out.loads;
    m->loaded = 1;
}
void nro_unload(module_t *m) {
    assert(m == selected && m->loaded && (!m->fini || out.fini));
    ++out.unloads;
    m->loaded = 0;
}
static void init(void) {
    assert(selected->loaded && out.loads && (!switching || dm_guest_as_contains(sp())));
    assert(handle.module == selected && handle.state == 1);
    ++out.init;
}
static void fini(void) {
    assert(selected->loaded && handle.state == 1 && !out.unloads && (!switching || dm_guest_as_contains(sp())));
    ++out.fini;
}
static void put(uint8_t *p, uint32_t value) { memcpy(p, &value, 4); }

// Save the expected call site independently of the host's stack switch.
__attribute__((naked)) static Result call_next(uintptr_t *dst, const char *name, void *fn, uintptr_t *pc) {
    __asm__ volatile("stp x29, x30, [sp, #-16]!\nmov x29, sp\nadr x4, 1f\nstr x4, [x3]\n"
                     "blr x2\n1: ldp x29, x30, [sp], #16\nret");
}

static void trial(unsigned i, const hle_ent *eos) {
    static const char *names[] = {"symbol", NULL, "vkHost", "vkUnknown", "", "vkGuest", "symbol", "v", "x"};
    const char *name = names[i % 9];
    memset(&out, 0, sizeof out);
    memset(modules, 0, sizeof modules);
    memset(data, i, sizeof data);
    memset(record, 0, sizeof record);
    switching = (i >> 1) & 1;
    scenario = i % 11;
    selected = &modules[i % 17];
    selected->base = data;
    selected->guest_size = 1 + i;
    selected->nro = 1;
    selected->loaded = i & 1;
    snprintf(selected->name, sizeof selected->name, "test%u", i);
    out.base = out.size = out.address = out.global = out.next = out.local = out.bytes = 0x1234;
    assert(USE(0, Initialize)() == 0);
    uintptr_t base = (uintptr_t)data;
    uintptr_t addresses[] = {0, base - 1, base, base + i, base + i + 1, base + i / 2, UINTPTR_MAX};
    out.range = USE(1, GetModuleAddressRange)(&out.base, &out.size, addresses[i % 7]);
    out.exact = USE(2, LookupModuleSymbolAtBase)(&out.address, base + (i & 1), name);
    out.lookup = USE(3, LookupSymbol)(i % 13 ? &out.global : NULL, name);
    uintptr_t pc = 0;
    out.after = call_next(&out.next, name, table[4].fn, &pc);
    assert(!name || out.pc == pc);
    size_t len = 64 + i;
    memcpy(data + 0x10, "NRO0", 4);
    put(data + 0x18, len);
    put(data + 0x38, i * 19780237u);
    if (scenario == 4) data[0x13]++;
    const void *image = scenario == 5 ? NULL : data;
    out.bss = USE(6, GetBufferSize)(i % 7 ? &out.bytes : NULL, image);
    memcpy(record, "NRR0", 4);
    record[5] = i % 3;
    size_t head = record[5] == 1 ? 0x4c0 : 0x340;
    unsigned offset = head + 8 + i % 30, count = i % 21;
    put(record + head, offset);
    put(record + head + 4, count);
    for (unsigned k = 0; k < count; k++) record[offset + 32 * k] = i % 4 == 1 || (k + i) % 3 == 0;
    if (i % 19 == 0) record[0] = 0;
    out.registration = USE(11, RegisterModuleInfo)(buffer, i % 31 ? record : NULL);
    USE(12, UnregisterModuleInfo)(buffer);
    selected->loaded = scenario == 3;
    selected->nro_size = len + (i % 6 == 0);
    CC_SHA256(data, (uint32_t)len, selected->sha256);
    if (i & 8) selected->init = (uintptr_t)init - base;
    if (i & 16) selected->fini = (uintptr_t)fini - base;
    handle = (ro_module){.pad = i + 1};
    if (i & 1) out.load = USE(7, LoadModule)(&handle, image, buffer, i * 43, i >> 2);
    else out.load = USE(8, LoadModule2)(&handle, image, buffer, i * 43, i >> 2, i);
    out.loaded = handle;
    if (!out.load) out.duplicate = USE(7, LoadModule)(&handle, image, NULL, 0, 0);
    out.single = USE(5, LookupModuleSymbol)(&out.local, &handle, name);
    ro_module invalid = handle;
    invalid.module = (uint8_t *)selected + 1;
    assert(USE(5, LookupModuleSymbol)(NULL, &invalid, name) == RO_FAIL);
    invalid.module = modules + g_nmod;
    assert(USE(5, LookupModuleSymbol)(NULL, &invalid, name) == RO_FAIL);
    out.optional = USE(5, LookupModuleSymbol)(NULL, &handle, "symbol");
    USE(10, UnloadModule)(&handle);
    out.unloaded = handle;
    out.eos = ((__typeof__(&h_eos_Initialize))eos->fn)(buffer);
    USE(9, Finalize)();
}

static void abort_expected(int signal) { _exit(signal == SIGABRT ? 86 : 87); }
static void capture(int fail) {
    scenario = 2;
    put(data + 0x18, 128);
    memcpy(data + 0x10, "NRO0", 4);
    CC_SHA256(data, 128, selected->sha256);
    fflush(NULL);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        signal(SIGABRT, abort_expected);
        setenv("DM_NRO_CAPTURE", fail ? "./missing" : ".", 1);
        USE(7, LoadModule)(NULL, data, NULL, 0, 0);
        _exit(1);
    }
    int status;
    assert(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == (fail ? 86 : 0));
    if (fail) return;
    char path[80];
    for (int j = 0; j < 32; ++j) snprintf(path + 2 * j, 3, "%02x", selected->sha256[j]);
    strcat(path, ".nro");
    FILE *f = fopen(path, "rb");
    uint8_t bytes[129];
    assert(f && fread(bytes, 1, sizeof bytes, f) == 128 && !memcmp(bytes, data, 128));
    assert(!fclose(f) && !unlink(path));
    strcat(path, ".partial");
    assert(access(path, F_OK));
}

int ro_compare(void) {
    stack = sp();
    unsigned long len;
    assert(getsectiondata(DM_HOST_IMAGE, "__DATA", "swforce", &len) && len == sizeof(table) * 2);
    assert(getsectiondata(DM_HOST_IMAGE, "__DATA", "swhle", &len) && len == sizeof(hle_ent) * 2);
    assert(!strcmp(feo_eos_services[0].name, hle_ent_h_eos_Initialize.name));
    for (int side = 0; side < 2; ++side) {
        assert(freopen(side ? "rust.log" : "ref.log", "w", stderr));
        for (int j = 0; j < 13; ++j) {
            table[j] = side ? feo_ro_services[j] : *original[j];
            assert(!strcmp(table[j].name, original[j]->name) && !strcmp(table[j].why, original[j]->why));
            assert(table[j].fn && !table[j].to);
        }
        for (int i = 0; i < 512; ++i) {
            trial(i, side ? feo_eos_services : &hle_ent_h_eos_Initialize);
            if (!side) expected[i] = out;
            else assert(!memcmp(&expected[i], &out, sizeof out));
        }
        capture(0);
        capture(1);
    }
    return 0;
}
