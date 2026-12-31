// Synthetic ELF images, never executed. Use the actual module_t from dm.h
// on both sides of every call, including callback and ownership checks.
#include "hle.h"
#include <assert.h>
#include <stdarg.h>
#include <sys/mman.h>
#include <sys/stat.h>

_Static_assert(sizeof(module_t) == 2616 && offsetof(module_t, symh) == 2408 &&
               offsetof(module_t, loaded) == 2460 && offsetof(module_t, arm32_desc) == 2576,
               "dm.h module ABI");
void dm_modules_teardown(void);
int dm_check_tables(void);
static dm_game_t game;
const dm_game_t *dm_game_cur(void) { return &game; }
int g_is_arm32;
uint8_t *g_guest32_base;
static uint32_t init_addr;
static arm32_mod_desc_t *desc;
static unsigned sealed, deactivated, forced, aliased, resolved;
static int failure;
static uint64_t gate_ret, gate_orig;
static char gate_kind[16];
static int gate_arg, gate_count;
struct dm_flags g_flag;

void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vfprintf(stderr, fmt, ap);
    va_end(ap);
    fputc('\n', stderr);
    // Observe fatal loader exits without creating crash reports.
    if (!strncmp(fmt, "[dm] FATAL ", 11)) exit(91);
}

void gate_register(uint64_t ret, const char *kind, int arg, uint64_t orig) {
    gate_count++;
    gate_ret = ret;
    gate_arg = arg;
    gate_orig = orig;
    strlcpy(gate_kind, kind, sizeof gate_kind);
}
void dm_gates_teardown(void) { gate_count = 0; }
uint64_t now_ns(void) { static uint64_t t; return t += 120000; }
void dm_exl_sync_all(void) { abort(); }
int dm_guest_file_map_bss(const char *name, void *base, size_t len) { return 0; }

#define GUEST_BYTES 0x800000
void arm32_runtime_init(void) {
    g_guest32_base = mmap(NULL, GUEST_BYTES, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0);
    assert(g_guest32_base != MAP_FAILED);
}
void arm32_teardown(void) {
    if (g_guest32_base) assert(!munmap(g_guest32_base, GUEST_BYTES));
    desc = NULL;
    g_guest32_base = NULL;
    g_is_arm32 = 0;
}
void arm32_register_module(arm32_mod_desc_t *d) { desc = d; }
uint32_t arm32_call(uint32_t addr, uint32_t a, uint32_t b, uint32_t c, uint32_t d) {
    assert(!(a | b | c | d));
    init_addr = addr;
    return 0;
}
int arm32_hle_is_forced(const char *name) { return !strcmp(name, "forced"); }
int arm32_hle_implements(const char *name) { return !strcmp(name, "host"); }
uint32_t arm32_hle_register(const char *name) { return ARM32_HLE_BASE + 4; }

int svc_nro_deactivate(module_t *m) {
    assert(m->loaded);
    if (failure == 5) return 0;
    m->loaded = 0;
    ++deactivated;
    return 1;
}
void hlecount_seal(void) { ++sealed; }
void *hlecount_wrap(const char *kind, const char *name, void *fn) {
    if (!strcmp(kind, "FORCE")) { assert(!strcmp(name, "forced")); ++forced; }
    else { assert(!strcmp(kind, "ALIAS") && !strcmp(name, "alias")); ++aliased; }
    return fn;
}
int hle_implements(const char *name) { return !strcmp(name, "host"); }
uint64_t resolve_import(module_t *m, const char *name) {
    ++resolved;
    return hle_implements(name) ? 0x20000000 : 0x10000000;
}
static void target(void) {}
DM_REGISTER("swforce", hle_force_ent, replacements[], {
    {"forced", (void *)target, "synthetic direct", NULL},
    {"alias", NULL, "synthetic alias", "shared"},
    {"missingAlias", NULL, "unbound alias", "noSuchSymbol"},
    {"unprobed", (void *)target, "optional probe", NULL}
});

#include "loader_layout.c"
#include "loader_bad_layout.c"
#include "loader_arm32.c"

enum { DATA = 0x8000, KEY = 0xc000, RELOC = 0x4800, RECORDS = 14 };
static const char *symbols[] = {"", "shared", "shared", "forced", "alias", "weak",
    "host", "late", "private", "_ZN2nn2ro6detail36g_pLookupGlobalManualFunctionPointerE",
    "missingAlias", "pluginOnly", "standalone", "late"};

static void make_module(const char *name, unsigned seed, unsigned index) {
    char path[96];
    snprintf(path, sizeof path, "%s.fixups.tsv", name);
    FILE *f = fopen(path, "wb");
    assert(f);
    fprintf(f, "# TEXT_END\t3000\n# RO_OFF\t4000\n# DATA_OFF\t8000\n"
               "# PATCH_OFF\t10000\n# KEY_PAGE_OFF\tc000\n# KEY_PAGE_SIZE\t4000\n"
               "# KEY_K18_IDX\t%u\n# KEY_KTLS_IDX\t%u\n# KEY_KTLR_IDX\t%u\n# KEY_KGATE_IDX\t%u\n",
            seed, seed+1, seed+2, seed+3);
    assert(!fclose(f));
    static _Alignas(16) uint8_t bytes[0x14000];
    memset(bytes, 0, sizeof bytes);
    const int plugin = index >= 2;
    uint32_t header = 0x40;
    memcpy(bytes + 4, &header, 4);
    memcpy(bytes + header, failure == 2 ? "NONE" : "MOD0", 4);
    *(uint32_t *)(bytes + header + 4) = 0x100 - header;
    *(uint32_t *)(bytes + header + 12) = 0x9d00 + seed - header;
    *(uint32_t *)(bytes + 0x30) = failure == 3 ? DATA - 8 : DATA;
    *(uint32_t *)(bytes + 0x34) = 0x1000;
    Elf64_Sym *syms = (Elf64_Sym *)(bytes + 0x4200);
    char *strings = (char *)(syms + RECORDS);
    unsigned pos = 0;
    for (unsigned i = 0; i < RECORDS; i++) {
        int weak = i == 5 || i == 6 || (i == 11 && !(plugin && failure == 7));
        int local = (i == 1 && ((seed & 1) || index == 1)) || i == 8;
        syms[i].st_info = (weak ? STB_WEAK : local ? STB_LOCAL : STB_GLOBAL) << 4;
        syms[i].st_other = i == 1 && (seed & 2) ? 2 : 0;
        syms[i].st_shndx = i && !weak && i != 11 && (plugin || (i != 7 && i != 13));
        syms[i].st_value = i == 9 ? DATA + 0x100 : 0x800 + 8 * (seed + i + index * 300);
        syms[i].st_name = pos;
        strcpy(strings + pos, symbols[i]);
        pos += strlen(symbols[i]) + 1;
    }
    Elf64_Rela *rela = (Elf64_Rela *)(bytes + RELOC);
    for (unsigned i = 0; i < RECORDS; i++) {
        uint64_t type = !i ? R_AARCH64_RELATIVE : i == 13 ? R_AARCH64_JUMP_SLOT :
                        (seed + i) % 2 ? R_AARCH64_ABS64 : R_AARCH64_GLOB_DAT;
        rela[i] = (Elf64_Rela){DATA + 8 * i, ((uint64_t)i << 32) | type, (int)(seed % 29) - 15};
    }
    uint64_t bitmap = ((uint64_t)(seed * 0x9e3779b9u) << 32) | (seed * 0x7fc823a7u) | 1;
    uint64_t relr[] = {failure == 8 ? 3 : DATA + 0x200, bitmap, 0x8000000000000003ULL};
    memcpy(bytes + 0x4c00, relr, sizeof relr);
    for (unsigned i = 0; i < 127; i++) *(uint64_t *)(bytes + DATA + 0x200 + i * 8) = seed + i;
    Elf64_Dyn dyn[] = {
        {DT_SYMTAB, {0x4200}}, {DT_STRTAB, {(uint64_t)(strings - (char *)bytes)}},
        {DT_RELA, {RELOC}}, {DT_RELASZ, {13 * sizeof *rela}},
        {DT_JMPREL, {RELOC + 13 * sizeof *rela}}, {DT_PLTRELSZ, {sizeof *rela}},
        {DT_RELR, {0x4c00}}, {DT_RELRSZ, {sizeof relr}},
        {DT_INIT, {0}}, {DT_FINI, {0x640}}, {DT_INIT_ARRAY, {0x8f00}},
        {DT_INIT_ARRAYSZ, {(seed % 7) * 8}}, {0, {0}}
    };
    memcpy(bytes + 0x100, dyn, sizeof dyn);
    snprintf(path, sizeof path, "%s.patched.bin", name);
    f = fopen(path, "wb");
    assert(f && fwrite(bytes, 1, sizeof bytes, f) == sizeof bytes && !fclose(f));
}

static void manifest_row(FILE *f, const char *name, unsigned id, unsigned seed) {
    fprintf(f, "%s ", name);
    for (unsigned i = 0; i < 32; i++) fprintf(f, "%02x", (id + i + seed) & 255);
    fprintf(f, " %u\n", 0x1000 + seed);
}

static void verify_relr(module_t *m, unsigned seed) {
    uint64_t *bitmap = (uint64_t *)(m->base + 0x4c00);
    for (unsigned i = 0; i < 127; i++) {
        int relative = !i || ((bitmap[1 + (i-1)/63] >> (1 + (i-1)%63)) & 1);
        uint64_t got = *(uint64_t *)(m->base + DATA + 0x200 + 8 * i);
        assert(got == seed + i + (relative ? (uintptr_t)m->base : 0));
    }
}

// The module array remains stable under concurrent symbol readers. A writer
// can change the activated order between any two calls.
#include <stdatomic.h>
#include <sched.h>
static atomic_int reader_started, reader_stop;
static void *watch_modules(void *arg) {
    module_t *a = g_mod + 2, *b = g_mod + 3;
    void *late_a = module_sym(a, "late"), *late_b = module_sym(b, "late");
    void *shared = module_sym(g_mod, "shared");
    do {
        void *late = guest_sym("late");
        assert(!late || late == late_a || late == late_b);
        late = guest_next_sym(g_mod[1].base, "late");
        assert(!late || late == late_a || late == late_b);
        late = guest_module_sym((uintptr_t)a->base, "late");
        assert(!late || late == late_a);
        assert(guest_sym("shared") == shared && module_of(late_b) == b);
        atomic_store(&reader_started, 1);
    } while (!atomic_load(&reader_stop));
    return NULL;
}

static void activation(unsigned seed) {
    const char *names[] = {"main", "mods/companion", "alpha", "beta"};
    for (unsigned i = 0; i < 4; ++i) make_module(names[i], seed, i);
    FILE *manifest = fopen("nro.tsv", "w");
    assert(manifest);
    fputs("# synthetic\n\n", manifest);
    if (failure == 9) fputs("wrong length\n", manifest);
    for (int i = 0; i < 18; i++) manifest_row(manifest, "refused", i, seed);
    manifest_row(manifest, "alpha", 50, seed);
    manifest_row(manifest, "beta", 51, seed);
    assert(!fclose(manifest));

    unsigned before = sealed;
    g_flag.imports = seed % 5 == 0;
    g_flag.bootprof = seed % 3 == 0;
    load_modules(".", names, failure == 1 ? 0 : 2);
    assert(sealed == before + 1 && g_nmod == 4 && !strcmp(dm_module_dir(), "."));
    assert(!strcmp(g_mod[1].dir, "mods") && !strcmp(g_mod[1].name, "companion"));
    module_t *main = g_mod, *other = g_mod + 1, *a = g_mod + 2 + (seed & 1), *b = g_mod + 2 + !(seed & 1);
    assert(main->base < other->base && !a->loaded && !b->loaded);
    assert(!a->pristine && !b->pristine && a->nro_size == 4096 + seed);
    assert(nro_find(a->sha256) == a && nro_find(b->sha256) == b);
    for (unsigned i = 0; i < 18; ++i) {
        uint8_t id[32];
        for (int k = 0; k < 32; k++) id[k] = (i + k + seed) & 255;
        assert(nro_refused(id) == (i < 16) && !nro_find(id));
    }
    assert(dm_game_imports("plug") && dm_game_imports("late") && !dm_game_imports("shared"));
    assert(guest_sym("shared") == module_sym(main, "shared"));
    assert(guest_next_sym(main->base, "shared") == other->base + other->symtab[2].st_value);
    assert(!guest_next_sym(b->base, "shared") && !guest_next_sym(NULL, "shared"));
    assert(!guest_module_sym((uintptr_t)a->base, "late") && !guest_sym("late"));
    assert(guest_lookup_symbol("forced") == (void *)target);
    assert(!guest_lookup_symbol("unprobed"));
    assert(guest_lookup_symbol("alias") == guest_sym("shared"));
    assert(guest_lookup_symbol("missingAlias") == guest_sym("missingAlias"));
    uintptr_t add = (int)(seed % 29) - 15;
    for (unsigned i = 0; i < 2; ++i) {
        module_t *m = &g_mod[i];
        assert(module_of(m->base + m->size - 1) == m && module_of(m->base + m->size) != m);
        assert(m->nsym == RECORDS && m->symh_mask == 31 && m->guest_size == 0xa000);
        assert(m->fini == 0x640 && m->init_array == 0x8f00 && m->init_arraysz == (seed % 7) * 8);
        uintptr_t *slot = (uintptr_t *)(m->base + DATA);
        assert(slot[0] == (uintptr_t)m->base + add);
        assert(slot[1] == (uintptr_t)module_sym(m, "shared") + add);
        assert(slot[2] == (uintptr_t)guest_sym("shared") + add);
        assert(slot[3] == (uintptr_t)target + add && slot[4] == (uintptr_t)guest_sym("shared") + add);
        assert(slot[5] == add && slot[6] == 0x20000000 + add);
        assert(slot[7] == 0x10000000 + add && slot[13] == 0x10000000);
        assert(slot[8] == (uintptr_t)module_sym(m, "private") + add);
        verify_relr(m, seed);
    }
    uintptr_t manual = *(uintptr_t *)(main->base + DATA + 0x100);
    assert(manual && manual == *(uintptr_t *)(other->base + DATA + 0x100));
    assert(!*(uintptr_t *)manual);
    *(uintptr_t *)manual = 1;
    run_module_inits();
    uintptr_t *slot = (uintptr_t *)(main->base + DATA);
    pthread_t observer;
    if (!failure) {
        atomic_store(&reader_started, 0);
        atomic_store(&reader_stop, 0);
        assert(!pthread_create(&observer, NULL, watch_modules, NULL));
        while (!atomic_load(&reader_started)) sched_yield();
    }
    nro_load(a);
    assert(a->loaded && a->pristine && !a->alone);
    if (failure == 4) nro_load(a);
    if (failure == 6) nro_unload_alone(a);
    void *late_a = module_sym(a, "late"), *late_b = module_sym(b, "late");
    assert(slot[7] == (uintptr_t)late_a + add && slot[13] == (uintptr_t)late_a);
    assert(guest_module_sym((uintptr_t)a->base, "late") == late_a);
    assert(guest_next_sym(other->base, "late") == late_a);
    verify_relr(a, seed);
    a->base[DATA + 0x800] = 19;
    a->base[DATA + 0x2000] = 22;
    nro_load(b);
    assert(guest_next_sym(a->base, "late") == late_b && slot[13] == (uintptr_t)late_a);
    nro_unload(a);
    assert(slot[7] == (uintptr_t)late_b + add && slot[13] == (uintptr_t)late_b);
    nro_load(a);
    assert(!a->base[DATA + 0x800] && !a->base[DATA + 0x2000] && a->loads == 2);
    verify_relr(a, seed);
    assert(guest_next_sym(b->base, "late") == late_a && guest_sym("late") == late_b);
    nro_unload(b);
    assert(slot[13] == (uintptr_t)late_a);
    nro_unload(a);
    assert(slot[13] == 0x10000000 && !guest_sym("late"));
    nro_load_alone(a);
    assert(a->loaded && a->alone && !guest_sym("late") && slot[13] == 0x10000000);
    uintptr_t *own = (uintptr_t *)(a->base + DATA);
    assert(own[2] == (uintptr_t)a->base + a->symtab[2].st_value + add);
    assert(own[3] == (uintptr_t)module_sym(a, "forced") + add && own[6] == add);
    verify_relr(a, seed);
    nro_unload_alone(a);
    assert(!a->loaded && !a->alone);
    if (!failure) {
        atomic_store(&reader_stop, 1);
        assert(!pthread_join(observer, NULL));
    }
    printf("activation %u forced=%u alias=%u resolved=%u deactivated=%u\n",
           seed, forced, aliased, resolved, deactivated);
    dm_modules_teardown();
    assert(!g_mod && !g_nmod && !guest_sym("shared"));
}

int main(int argc, char **argv) {
    failure = argc == 2 ? atoi(argv[1]) : 0;
    assert(!dm_check_tables());
    if (failure >= 10) fixture_bad_layout(failure - 9);
    if (!failure) {
        loader_arm32();
        loader_layout();
    }
    assert(!mkdir("mods", 0700) || errno == EEXIST);
    for (unsigned seed = 0; seed < (failure ? 1 : 256); seed++) activation(seed);
    assert(!failure);
    puts("complete");
}
