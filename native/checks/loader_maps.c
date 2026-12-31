// Compare the original loader and the Rust mapping layer side by side. Use
// the same thread-local page setup in both. Mapped bytes are never executed.
#define DM_ARM32_IMPL 1
#define DM_GAME_PROFILE_IMPL 1
#define DM_LOG_IMPL 1
#define g_mod ref_mod
#define g_nmod ref_nmod
#define g_key18 ref_key18
#define g_keytls ref_keytls
#define g_keytlr ref_keytlr
#define g_keygate ref_keygate
#define dm_jit_layout_base ref_jit_layout_base
#define dm_jit_serve_dir ref_jit_serve_dir
#define dm_mod_rtld_slot ref_mod_rtld_slot
#include "loader.c"
#undef g_mod
#undef g_nmod
#undef dm_jit_layout_base
#undef dm_jit_serve_dir
#undef dm_mod_rtld_slot
#include <assert.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <stdarg.h>
#include <sys/wait.h>

enum { PG = 0x4000, N = 4, TRIALS = 208 };
static dm_game_t profile;
static int bss_count, registered;
int g_is_arm32;
uint8_t *g_guest32_base;
static char expected_error[128];

void rust_begin(module_t *, int);
void rust_image(module_t *);
void rust_end(int);
const char *dm_jit_serve_dir(void);
uint8_t *dm_jit_layout_base(void);
uint8_t *dm_mod_rtld_slot(size_t *);

void maps_install(module_t *m) { install_key_page(m); }
const dm_game_t *dm_game_cur(void) { return &profile; }
void dm_log(const char *fmt, ...) {
    if (!strstr(fmt, "FATAL")) return;
    char line[512];
    va_list args;
    va_start(args, fmt);
    vsnprintf(line, sizeof line, fmt, args);
    va_end(args);
    if (expected_error[0] && strstr(line, expected_error)) _exit(77);
    fprintf(stderr, "%s\n", line);
    _exit(78);
}
int dm_guest_file_map_bss(const char *name, void *addr, size_t len) {
    assert(*name && len == PG && !*(uint8_t *)addr);
    ++bss_count;
    return 0;
}
void arm32_runtime_init(void) {
    g_guest32_base = mmap(NULL, ARM32_MOD_END, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0);
    assert(g_guest32_base != MAP_FAILED);
}
void arm32_register_module(arm32_mod_desc_t *d) {
    assert(d->guest_base >= ARM32_MOD_START && d->tr_off && d->tr_base);
    ++registered;
}
void arm32_teardown(void) {
    if (g_guest32_base) assert(!munmap(g_guest32_base, ARM32_MOD_END));
    g_guest32_base = NULL;
    g_is_arm32 = 0;
}

static int permissions(const void *p) {
    mach_vm_address_t addr = (uintptr_t)p;
    mach_vm_size_t size;
    vm_region_basic_info_data_64_t info;
    mach_msg_type_number_t count = VM_REGION_BASIC_INFO_COUNT_64;
    mach_port_t port = MACH_PORT_NULL;
    kern_return_t kr = mach_vm_region(mach_task_self(), &addr, &size, VM_REGION_BASIC_INFO_64,
                                     (vm_region_info_t)&info, &count, &port);
    if (port) mach_port_deallocate(mach_task_self(), port);
    return kr || addr > (uintptr_t)p ? -1 : info.protection;
}

static void write_file(const char *path, const void *bytes, size_t n) {
    FILE *f = fopen(path, "wb");
    assert(f && fwrite(bytes, 1, n, f) == n && !fclose(f));
}

static void begin(int rust, module_t *mods, int startup, int count) {
    bss_count = registered = 0;
    if (rust) rust_begin(mods, startup);
    else {
        ref_mod = mods;
        ref_nmod = count;
        jit_layout_init();
        mod_span_init(startup);
    }
}

static void finish(int rust, int count) {
    if (rust) {
        rust_end(count);
        arm32_teardown();
    } else {
        // The pinned loader leaves ownership of its ARM index unclaimed.
        for (int i = 0; i < count; ++i) free(ref_mod[i].tr_off);
        dm_modules_teardown();
    }
    size_t page = 99;
    assert(!(rust ? dm_mod_rtld_slot(&page) : ref_mod_rtld_slot(&page)) && page == 99);
    assert(!(rust ? dm_jit_layout_base() : ref_jit_layout_base()));
}

static uint8_t contents[N][7 * PG];
static size_t lengths[N];

static void prepare(module_t *m, unsigned i, unsigned seed) {
    unsigned v = seed * 17 + i;
    snprintf(m->name, sizeof m->name, "image%u", i);
    m->dir = g_module_dir;
    m->text_end = PG - v % 255;
    m->nro = i == N - 1;
    m->key_page_off = 3 * PG;
    m->key_page_size = PG;
    size_t fragment = v % 19 == 1 ? 0 : v * 8191u % (2 * PG + 1);
    if (v & 1) {
        m->patch_off = -(int64_t)(2 + v % 3) * PG;
        m->file_image_len = 2 * PG;
        m->back_len = v & 2 ? PG : 0;
        m->back_off = m->back_len ? 4 * PG : 0;
        m->image_size = 4 * PG + m->back_len;
        lengths[i] = 2 * PG + fragment + m->back_len;
    } else {
        m->patch_off = 4 * PG;
        lengths[i] = 4 * PG + fragment;
    }
    for (size_t k = 0; k < lengths[i]; ++k) contents[i][k] = (uint8_t)(k * 101 + v * 37 + k / 4096);
    m->n_alias_cut = 1 + v % 32;
    for (int j = 0; j < m->n_alias_cut; ++j) {
        size_t off = j * 64 + v % 32, len = (v + j) % 16 + 1;
        m->alias_cut[j].len = len;
        m->alias_cut[j].off = off;
        memcpy(m->alias_cut[j].cut, contents[i] + off, len);
        memset(m->alias_cut[j].orig, 0xa0 + j, len);
    }
    char path[80];
    snprintf(path, sizeof path, "%s.patched.bin", m->name);
    write_file(path, contents[i], lengths[i]);
}

static void trial(unsigned seed, int serve) {
    module_t template[N] = {0};
    for (unsigned i = 0; i < N; ++i) prepare(&template[i], i, seed);
    profile.mem_39bit = seed % 6 == 1;
    setenv("DM_KEEP_ALIAS_CUTS", seed % 6 == 2 ? "yes" : seed % 6 ? "0" : "", 1);
    setenv("DM_ALIAS_SIZE", seed % 6 == 3 ? "0x10000000" : seed % 6 == 4 ? "0x1000000000" : "", 1);
    if (serve) {
        size_t pre = template[0].patch_off < 0 ? -template[0].patch_off : 0;
        size_t span = pre ? template[0].image_size : (lengths[0] + PG - 1) & ~(PG - 1);
        FILE *f = fopen("jit.tsv", "w");
        assert(f);
        fprintf(f, "# fixture\nlayout\t0x4000\t0x8000\t10000\nmod\timage0\t20000\t%zx\t%zx\n", span, pre);
        fprintf(f, "req\t0\nmod\timage1\t0\t0\t0\n");
        assert(!fclose(f));
    }
    int startup = seed % 5 ? N - 1 : 1;
    for (int rust = 0; rust <= 1; ++rust) {
        module_t *mods = malloc(sizeof template);
        assert(mods);
        memcpy(mods, template, sizeof template);
        begin(rust, mods, startup, N);
        size_t pg = 0;
        uint8_t *rtld = rust ? dm_mod_rtld_slot(&pg) : ref_mod_rtld_slot(&pg);
        uint8_t *jit = rust ? dm_jit_layout_base() : ref_jit_layout_base();
        assert((!!jit) == serve && (!!rtld) == (startup > serve));
        if (rtld) assert(pg == PG && !permissions(rtld) && !permissions(rtld + 3 * PG));
        uint8_t *next = rtld ? rtld + 4 * PG : NULL;
        int bss = 0;
        for (int i = 0; i < N; ++i) {
            module_t *m = &mods[i];
            if (rust) rust_image(m); else map_image(m, m->dir);
            size_t pre = m->patch_off < 0 ? -m->patch_off : 0;
            uint8_t *base = m->base;
            if (serve && i == 0) assert(base == jit + 0x20000 && !m->span_slot);
            else if (i < startup) {
                assert(m->span_slot == next && base == next + pre && m->span_len == pre + m->size);
                next += m->span_len;
                assert(permissions(next) == 0);
                next += PG;
            } else assert(!m->span_slot);
            assert(permissions(base) == 5 && permissions(base + PG) == 3 && permissions(base + PG * 3) == 1);
            assert(!memcmp(base + PG, contents[i] + PG, PG));
            int restore = seed % 6 == 0 || seed % 6 >= 4;
            for (int j = 0; j < m->n_alias_cut; ++j) {
                const uint8_t *expect = restore ? m->alias_cut[j].orig : m->alias_cut[j].cut;
                assert(!memcmp(base + m->alias_cut[j].off, expect, m->alias_cut[j].len));
            }
            if (pre) {
                size_t bytes = lengths[i] - m->file_image_len - m->back_len;
                assert(m->patch_len == ((bytes + PG - 1) & ~(PG - 1)) && m->size == m->image_size);
                assert(!memcmp(base - pre, contents[i] + 2 * PG, bytes) && base[2 * PG] == 0);
                if (bytes) assert(permissions(base - pre) == 5);
                if (pre > m->patch_len) assert(!permissions(base - pre + m->patch_len));
                if (m->back_len) {
                    assert(permissions(base + m->back_off) == 5);
                    assert(!memcmp(base + m->back_off, contents[i] + lengths[i] - PG, PG));
                }
                bss += !m->nro;
            } else {
                assert(m->size == ((lengths[i] + PG - 1) & ~(PG - 1)));
                if (lengths[i] > 4 * PG) {
                    assert(permissions(base + 4 * PG) == 5);
                    assert(!memcmp(base + 4 * PG, contents[i] + 4 * PG, lengths[i] - 4 * PG));
                }
            }
        }
        assert(bss_count == bss);
        uint8_t *independent = mods[N - 1].base;
        finish(rust, N);
        assert(permissions(independent) == -1);
        if (rtld) assert(permissions(rtld) == -1);
        if (jit) assert(permissions(jit) == -1);
    }
}

static void arm_trial(unsigned seed, int fault) {
    uint8_t raw[1024], code[2 * PG + 16];
    size_t code_size = 256 + (seed * 1543 % 32000);
    memset(raw, (int)seed, sizeof raw);
    memset(code, (int)(seed + 1), code_size);
    write_file("arm.bin", raw, sizeof raw);
    write_file("arm.tr.bin", code, code_size);
    uint32_t text = 4 * (8 + seed % 63), pairs = fault ? 2 : seed % 9;
    uint32_t idx[96] = {ARM32_TR_MAGIC, ARM32_TR_VERSION, text, (uint32_t)code_size};
    size_t end = 4;
    for (unsigned i = 0; i < text; i += 4) idx[end++] = i;
    for (unsigned i = 0; i < pairs; ++i) {
        idx[end++] = 2 * i + 1;
        idx[end++] = 4 * i;
    }
    size_t bytes = end * 4;
    switch (fault) {
        case 1: bytes = 15; break;
        case 2: idx[0] = 0; break;
        case 3: idx[1] = 2; break;
        case 4: ++idx[2]; break;
        case 5: idx[2] = 0x100000; break;
        case 6: ++idx[3]; break;
        case 7: --bytes; break;
        case 8: idx[2] = 4; break;
        case 9: idx[end - 2] = 2; break;
        case 10: idx[end - 2] = text + 1; break;
        case 11: idx[end - 2] = 1; break;
        case 12: idx[end - 1] = 3; break;
        case 13: idx[end - 1] = 0x100000; break;
    }
    write_file("arm.tr.idx", idx, bytes);
    for (int rust = 0; rust <= 1; ++rust) {
        pid_t child = fault ? fork() : 0;
        if (fault) assert(child >= 0);
        if (child) {
            int status;
            assert(waitpid(child, &status, 0) == child);
            assert(WIFEXITED(status) && WEXITSTATUS(status) == 77);
            continue;
        }
        module_t *m = calloc(1, sizeof *m);
        assert(m);
        strcpy(m->name, "arm");
        m->dir = g_module_dir;
        m->is_arm32 = 1;
        m->image_size = fault == 14 ? ARM32_MOD_END : 0x4000 + 4096 * seed;
        begin(rust, m, 0, 1);
        if (rust) rust_image(m); else map_image(m, m->dir);
        assert(!fault);
        assert(registered == 1 && m->guest_base32 == ARM32_MOD_START);
        assert(m->size == ((m->image_size + 0xffff) & ~0xffffu));
        assert(m->tr_map_size == PG + ((code_size + PG - 1) & ~(PG - 1)));
        assert(permissions(m->base) == 3 && permissions(m->tr_map) == 1);
        assert(permissions(m->tr_map + PG) == 5 && *(uint32_t *)m->tr_map == ARM32_MOD_START);
        assert(!memcmp(m->base, raw, sizeof raw));
        assert(!memcmp(m->tr_map + PG, code, code_size));
        assert(!memcmp(m->tr_off, idx + 4, bytes - 16));
        assert(m->arm32_desc.thumb_count == pairs && m->arm32_desc.text_size == text);
        assert(m->arm32_desc.tr_base == m->tr_map + PG && m->arm32_desc.tr_off == m->tr_off);
        uint8_t *code_map = m->tr_map;
        finish(rust, 1);
        assert(permissions(code_map) == -1);
    }
}

static void malformed(int serve) {
    const char *errors[] = { "open ./image0.patched.bin", "shorter than FILE_IMAGE_LEN",
        "does not fit", "does not hold the bytes", "does not hold the bytes",
        "DM_ALIAS_SIZE", "DM_ALIAS_SIZE", "no ./jit.tsv", "no layout", "no layout",
        "rebuild the image", "rebuild the image" };
    for (int i = serve ? 7 : 0; i < (serve ? 12 : 7); ++i) {
        for (int rust = 0; rust <= 1; ++rust) {
            pid_t child = fork();
            assert(child >= 0);
            if (child) {
                int status;
                assert(waitpid(child, &status, 0) == child);
                if (!(WIFEXITED(status) && WEXITSTATUS(status) == 77)) {
                    fprintf(stderr, "Mapping case %d rust=%d status=%d\n", i, rust, status);
                    abort();
                }
                continue;
            }
            strcpy(expected_error, errors[i]);
            module_t m = {0};
            prepare(&m, 0, 3);
            profile.mem_39bit = 0;
            unsetenv("DM_ALIAS_SIZE");
            unsetenv("DM_KEEP_ALIAS_CUTS");
            if (i == 0) assert(!unlink("image0.patched.bin"));
            if (i == 1) assert(!truncate("image0.patched.bin", PG));
            if (i == 2) m.patch_off = -PG;
            if (i == 3) m.alias_cut[0].cut[0] ^= 1;
            if (i == 4) m.alias_cut[0].off = m.text_end + 1;
            if (i == 5) setenv("DM_ALIAS_SIZE", "0x4000", 1);
            if (i == 6) setenv("DM_ALIAS_SIZE", "0x10000001", 1);
            if (i == 7) unlink("jit.tsv");
            if (i >= 8) {
                FILE *f = fopen("jit.tsv", "w");
                assert(f);
                if (i != 8) fprintf(f, "layout\t4000\t0\t10000\n");
                if (i != 9) fprintf(f, "mod\timage0\t20000\t%zx\t%zx\n",
                    (size_t)m.image_size + (i == 10 ? PG : 0), (size_t)-m.patch_off + (i == 11 ? PG : 0));
                assert(!fclose(f));
            }
            begin(rust, &m, 1, 1);
            if (rust) rust_image(&m); else map_image(&m, m.dir);
            _exit(79);
        }
    }
}

void compare_mappings(void) {
    strcpy(g_module_dir, ".");
    create_keys();
    int serve = !!getenv("DM_JIT_SERVE");
    assert(!!dm_jit_serve_dir() == serve && !!ref_jit_serve_dir() == serve);
    if (serve) assert(!strcmp(ref_jit_serve_dir(), dm_jit_serve_dir()));
    for (unsigned i = 0; i < TRIALS; ++i) trial(i, serve);
    if (!serve) {
        for (unsigned i = 0; i < TRIALS; ++i) arm_trial(i, 0);
        const char *errors[] = { NULL, "short tr.idx", "magic/version", "magic/version",
            "invalid ARM index", "invalid ARM index", "invalid ARM index", "invalid Thumb index size",
            "invalid Thumb index size", "bad Thumb index entry", "bad Thumb index entry",
            "bad Thumb index entry", "bad Thumb index entry", "bad Thumb index entry", "modules exceed" };
        for (int i = 1; i <= 14; ++i) {
            strcpy(expected_error, errors[i]);
            arm_trial(42, i);
        }
        puts("Loader mappings matched 208 ARM32 trials and 14 invalid inputs");
    }
    malformed(serve);
    printf("Loader mappings matched %d startup layouts (%s), guard pages, teardown and %d errors\n",
           TRIALS, serve ? "JIT slots" : "standalone", serve ? 5 : 7);
}
