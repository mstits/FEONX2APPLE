// Synthetic mapped modules, never executed. Compare probes and diagnostic
// output against the pinned loader, including repeated host lifetimes.
#include <assert.h>
#include <limits.h>
#ifdef REFERENCE
#include "loader.c"
#else
#include "hle.h"
int dm_check_tables(void);
void dm_modules_teardown(void);
void dm_gates_teardown(void) {}
#endif

#define LIST "_ZN2nn8settings25GetAvailableLanguageCodesEPNS0_12LanguageCodeEi"
#define COUNT "_ZN2nn8settings29GetAvailableLanguageCodeCountEv"
#define SET16 "_ZN2nn5swkbd14SetInitialTextEPNS0_15ShowKeyboardArgEPKDs"
#define SET8 "_ZN2nn5swkbd18SetInitialTextUtf8EPNS0_15ShowKeyboardArgEPKc"

// A forced alias targeting another active entry fails dm_check_tables.
// It succeeds exactly when the loader disabled BOTH language entries.
HLE_FORCE_DIRECT(LIST, "fixture", void, language_list, void) {}
HLE_FORCE_DIRECT(COUNT, "fixture", void, language_count, void) {}
HLE_FORCE_ALIAS("list_alias", LIST, "fixture");
HLE_FORCE_ALIAS("count_alias", COUNT, "fixture");

enum { RO = 0x2000, DATA = 0x3000, LIMIT = 0x3800, SIZE = 0x4000 };
static _Alignas(4096) uint8_t images[4][SIZE];
static const char strings[] = "\0" LIST "\0" COUNT "\0" SET16 "\0" SET8;
enum {
    L = 1, C = L + sizeof LIST, U16 = C + sizeof COUNT, U8 = U16 + sizeof SET16
};
static Elf64_Sym symbols[6];

static void order(unsigned i) {
    static const char *names[] = {
        "main", "subsdk17", "subsdk9", "sdk", "subsdk0", "subsdk0b", "subsdk01",
        "subsdk", "subsdk000", "sdk", "subsdk1", "SUBSDK1", "subsdk123456789",
        "subsdk-8", "subsdk4", "subsdk15", "subsdk2", "subsdk10", "subsdk77",
        "subsdk8", "subsdk00", "subsdk023", "subsdk90", "subsdk35", "subsdk+1",
    };
    enum { N = sizeof names / sizeof *names };
    g_mod = calloc(N, sizeof *g_mod);
    assert(g_mod);
    g_nmod = i % 11 ? N : (int)(i % N);
    for (unsigned j = 0; j < N; ++j)
        strlcpy(g_mod[j].name, names[(i + 7 * j) % N], sizeof g_mod[j].name);
    int caps[] = {-1, 0, 1, 16, (int)(i % (N + 1)), N};
    for (unsigned k = 0; k < sizeof caps / sizeof *caps; k++) {
        module_t *list[N + 1] = {0};
        int n = dm_sdk_modules(list, caps[k]);
        assert(n >= 0 && n <= N && (caps[k] < 0 ? n == 0 : n <= caps[k]) && !list[n]);
        printf(" %d[", n);
        for (int j = 0; j < n; ++j) {
            assert(list[j] >= g_mod && list[j] < g_mod + g_nmod);
            printf("%td,", list[j] - g_mod);
        }
        printf("]");
    }
}

static void version(module_t *m, unsigned i) {
    uint8_t *base = m->base;
    // A tag without a valid prefix and a variant without any digits.
    strcpy((char *)base + RO, "_nnSdk-88 NintendoSDK_nnSdk-Bad__2");
    static const char *tags[] = {
        "NintendoSDK_nnSdk-", "NintendoSdk_nnSdk-Generic_", "nINTENdoSDk_nnSdk-A",
        "NintendoSDK_nnSdk-_", "NintendoSDK_nnSdk-Var__", "XintendoSDK_nnSdk-",
        "NintendoSDK_nnSdk-a_", "NintendoSDK_nnSdk-", "NintendoSDK_nnSdk-Generic_"
    };
    unsigned v = i % 9;
    size_t pos = v == 8 ? LIMIT + 40 : v == 7 ? DATA + 128 : RO + 96;
    snprintf((char *)base + pos, 96, "%s%u_12_17", tags[v], i % 43);
    if (i % 19 == 0) strcpy((char *)base + RO + 48, "NintendoSDK_nnSdk-0_12");
    if (i % 29 == 0) strcpy((char *)base + LIMIT + 96, "spec: Ounce");
    if (i % 31 == 0) strcpy((char *)base + RO + 48, "NintendoSDK_nnSdk-4294967295");
}

static void language(module_t *m, unsigned i) {
    static const char *sdk[] = {
        "20.5.19", "20.5.25", "21.4.0", "21.4.1", "22.2.8", "22.2.10", "21.4.4", "21.4.01"
    };
    char tag[80];
    int len = snprintf(tag, sizeof tag, "FS_ACCESS: { sdk_version: %s, spec: %s }",
                       sdk[i % 8], i % 11 ? "Ounce" : "NX");
    strcpy((char *)m->base + RO + 240, "FS_ACCESS: { sdk_version: ? }");
    size_t p = i % 7 == 0 ? DATA + 16 : i % 7 == 1 ? DATA - len + 1 :
               i % 7 == 2 ? DATA - len : RO + 360;
    strcpy((char *)m->base + p, tag);
}

static uint32_t adr_bits(int imm) {
    return ((unsigned)imm & 3) << 29 | (((unsigned)imm >> 2) & 0x7ffff) << 5;
}

static void nvn1(uint8_t *base, unsigned i, unsigned pc, unsigned table) {
    unsigned a = (i & 1) ? 0x600 : 0x640, b = (i & 1) ? 0x640 : 0x600;
    unsigned variant = i % 19;
    if (variant == 1) table = DATA - 4;
    if (variant == 2) table++;
    uint32_t *w = (uint32_t *)(base + pc);
    w[0] = 0x90000009 | adr_bits(table / 4096 - pc / 4096);
    w[1] = 0x91000129 | ((table & 4095) << 10);
    w[2] = 0xb8a87928;
    w[3] = 0x8b090108;
    w[4] = 0x528006a0;
    w[5] = 0xd61f0100;
    if (variant == 3) w[2] ^= 1;
    int32_t offsets[] = {(int)(a - table), (int)(b - table)};
    if (variant == 4) offsets[0]++;
    if (variant == 5) offsets[1] = 0;
    memcpy(base + table, offsets, sizeof offsets);
    uint32_t epilogue[] = {0xa9427bfd, 0xa9414ff4, 0x9100c3ff, 0xd65f03c0};
    if (variant == 6) epilogue[3] = 0;
    memcpy(base + a, epilogue, sizeof epilogue);
    uint32_t *value = (uint32_t *)(base + b);
    value[0] = 0x52800000 | (((i * 157) & 0xffff) << 5);
    value[1] = 0x14000000 | (((a - b - 4) / 4) & 0x03ffffff);
    if (variant == 7) value[1]++;
}

static unsigned nvn2(uint8_t *base, unsigned i) {
    unsigned variant = i % 23, last = 2 + i % 24, pc = 0x1000 + (i % 79) * 4;
    unsigned table = RO + 0xb00, cases = i & 1 ? 0x800 : 0x1500;
    if (variant == 1) table = LIMIT - last;
    if (variant == 2) table = LIMIT - last - 1;
    if (variant == 3) table = RO - 128;
    uint32_t *w = (uint32_t *)(base + pc);
    w[-8] = 0x7100001f | (last << 10);
    w[0] = 0x52801ce0;
    w[1] = 0x10000001 | adr_bits((int)(cases - pc - 4));
    w[2] = 0x90000002 | adr_bits(table / 4096 - (pc + 8) / 4096);
    w[3] = 0x91000042 | ((table & 4095) << 10);
    w[4] = 0x38606800;
    w[8] = 0xd61f0020;
    if (variant == 4) w[4] = 0;
    if (variant == 5) w[8] = 0;
    if (variant == 6) w[-8] = 0x7100041f;
    if (variant == 7) w[1] = 0;
    if (variant == 8) w[3] = 0;
    for (unsigned j = 0; j <= last; j++) {
        base[table + j] = j * 2;
        uint32_t *entry = (uint32_t *)(base + cases + j * 8);
        entry[0] = 0x52800000 | (((i * 257 + j) & 0xffff) << 5);
        entry[1] = 0x14000000;
        if (j % 7 == 2) entry[1] = 0;
        if (j % 7 == 3) entry[0] |= 1;
    }
    return last;
}

static void keyboard(module_t *m, unsigned i) {
    symbols[1] = (Elf64_Sym){L, 16, 0, i % 13 != 2, 0x10, 8};
    symbols[2] = (Elf64_Sym){C, 16, 0, i % 13 != 3, 0x20, 8};
    symbols[3] = (Elf64_Sym){U16, 0, 0, 1, 0x30, 8}; // Earlier local definition.
    symbols[4] = (Elf64_Sym){U16, 16, 0, i % 5 != 0, 0x1900, 24};
    symbols[5] = (Elf64_Sym){U8, 16, 0, i % 5 != 1, 0x1a00, 24};
    unsigned variant = i % 21;
    for (unsigned j = 4; j <= 5; j++) {
        uint32_t *w = (uint32_t *)(m->base + symbols[j].st_value);
        unsigned rn = (i % 31) << 5, off = 0x3c8 + (i % 392) * 8;
        w[0] = 0xb9000001 | rn | (0xf0 << 10);
        w[1] = 0xb9000002 | rn | (0xf1 << 10);
        w[2] = 0xf9400003 | rn | ((off / 8) << 10);
        w[3] = w[0];
        w[4] = w[2];
        if (variant == 0) w[1] ^= 32;
        if (variant == 1) w[3] ^= 64;
        if (variant == 2) w[4] ^= 1024;
        if (variant == 3 && j == 5) w[4] = w[2] = 0xf9400003 | rn | (0x80 << 10);
        if (variant == 4) symbols[j].st_size = 12;
        if (variant == 5) symbols[j].st_size = 0x1001;
        if (variant == 6) symbols[j].st_value++;
        if (variant == 7) symbols[j].st_value = RO - 8;
        if (variant == 8) w[2] = w[4] = 0xf9400003 | rn | (0x78 << 10);
    }
    if (!m->is_arm32) {
        m->symtab = symbols;
        m->strtab = strings;
        m->nsym = 6;
    }
}

int loader_sdk_compare(void) {
    unsigned versions = 0, lang = 0, v1 = 0, v2 = 0, work = 0;
    for (unsigned i = 0; i < 768; i++) {
        printf("%u", i);
        order(i);
        memset(images, 0, sizeof images);
        g_nmod = 4;
        for (int k = 0; k < g_nmod; k++) {
            module_t *m = &g_mod[k];
            strlcpy(m->name, (const char *[]){"main", "subsdk11", "subsdk2", "sdk"}[k], sizeof m->name);
            m->base = images[k];
            m->size = SIZE;
            m->text_end = m->ro_off = RO;
            m->data_off = DATA;
            m->key_page_off = LIMIT;
        }
        version(g_mod, 42); // Unrelated modules must not influence the result.
        module_t *m = &g_mod[1 + i % 3];
        if (i % 17 == 0) m->is_arm32 = 1;
        if (i % 37 == 0) strlcpy(g_mod[3].name, "plugin", sizeof g_mod[3].name);
        version(m, i);
        if (i % 10 == 0 && m != &g_mod[3]) version(&g_mod[3], 7);
        language(m, i);
        nvn1(m->base, i, 0x100 + (i % 97) * 4, RO + 0x800);
        if (i % 19 == 8) nvn1(m->base, i, 0x400, RO + 0x820);
        unsigned last = nvn2(m->base, i);
        keyboard(m, i);
        int major = dm_sdk_major(), ounce = dm_sdk_ounce(), local = !dm_check_tables();
        int minor = dm_sdk_nvn1_minor();
        size_t offset = dm_sdk_swkbd_workbuf_offset();
        printf(" %d %d %d %d %zu", major, ounce, local, minor, offset);
        versions += major >= 0;
        lang += local;
        v1 += minor >= 0;
        work += offset != 0;
        for (unsigned j = 0; j <= last + 1; j++) {
            int value = -2;
            int ok = dm_sdk_nvn2_item(j, &value);
            printf(" %d/%d", ok, value);
            if (j == 0) v2 += ok;
            if (!ok) assert(value == -2);
        }
        int ignored = -2;
        assert(!dm_sdk_nvn2_item(UINT_MAX, &ignored) && ignored == -2);
        // Changing the strings and dispatch must not invalidate the cache.
        memset(m->base + RO, 0, 512);
        memset(m->base + 0x1000, 0, 512);
        assert(dm_sdk_major() == major && dm_sdk_ounce() == ounce);
        int value = -2, ok = dm_sdk_nvn2_item(1, &value);
        printf(" %d/%d\n", ok, value);
        for (int k = 0; k < g_nmod; ++k) g_mod[k].base = NULL; // Static fixture storage.
        dm_modules_teardown();
        assert(!g_mod && !g_nmod);
    }
    printf("hits %u %u %u %u %u\n", versions, lang, v1, v2, work);
    assert(versions >= 200 && lang >= 200 && v1 >= 200 && v2 >= 200 && work >= 200);
    return 0;
}

#ifdef REFERENCE
int main(void) { return loader_sdk_compare(); }
#endif
