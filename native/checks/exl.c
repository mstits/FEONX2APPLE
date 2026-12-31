
// Also compare both implementations on identical synthetic inputs. Exercise
// only the fixture's own module image and data pages.
static void compare_discovery(void) {
    char overlays[4096];
    for (int i = 0; i < 256; ++i) {
        snprintf(overlays, sizeof overlays, "%s/missing::%s/modA%s:%s/modA/romfs/", g_test_dir,
                 g_test_dir, (const char *[]){"", "/", "/RomFS/", "/romfs///"}[i % 4], g_test_dir);
        assert(setenv("DM_ROMFS_OVERLAY", overlays, 1) == 0);
        const char *a[16] = {"main"}, *b[16] = {"main"};
        int n = 1;
        if (i & 4) a[n] = b[n] = "/other/subsdk2", ++n;
        if (i & 8) a[n] = b[n] = "subsdk9", ++n;
        if (i & 16) a[n] = b[n] = "/other/sdk", ++n;
        int room = i >> 5;
        int na = original_mod_modules(a, n, room);
        int nb = dm_exl_mod_modules(b, n, room);
        assert(na == nb && na >= n && na <= n + room);
        for (int j = 0; j < na; ++j) {
            assert(!strcmp(a[j], b[j]));
            if (strstr(a[j], "/nxnative/")) {
                free((void *)a[j]);
                free((void *)b[j]);
            }
        }
    }
    unsetenv("DM_ROMFS_OVERLAY");
}

typedef struct { int found; uint64_t base, len, kind, perms; } query_row;
static query_row query[256];

static void regions(int original) {
    if (original) original_fake_rtld(); else dm_exl_fake_rtld();
    uint64_t start = (uintptr_t)g_test_rtld_slot, len = 3 * g_test_rtld_pg;
    assert((original ? original_rtld_base() : dm_exl_rtld_base()) == start);
    assert((original ? original_rtld_size() : dm_exl_rtld_size()) == len);
    int (*lookup)(uint64_t, uint64_t *, uint64_t *, uint64_t *, uint64_t *) =
        original ? original_rtld_query : dm_exl_rtld_query;
    for (int i = 0; i < 256; ++i) {
        uint64_t address = start + (i * 877u) % (len + 1000) - 500;
        if (i < 12) address = start + (i / 3) * g_test_rtld_pg + i % 3 - 1;
        query_row row = {0};
        row.found = lookup(address, &row.base, &row.len, &row.kind, &row.perms);
        if (original) query[i] = row;
        else {
            query_row expected = query[i];
            assert(expected.found == row.found && expected.base == row.base &&
                   expected.len == row.len && expected.kind == row.kind && expected.perms == row.perms);
        }
    }
}

enum { WORDS = 64 };
static uint32_t expected[256][WORDS];
static void windows(int original) {
    void (*prepare)(uint64_t) = original ? original_code_prepare : dm_exl_code_prepare;
    int (*add)(uint64_t, uint64_t, uint64_t) = original ? original_view_add : dm_exl_view_add;
    int (*remove_view)(uint64_t, uint64_t, uint64_t) = original ? original_view_remove : dm_exl_view_remove;
    void (*sync_views)(void) = original ? original_sync_all : dm_exl_sync_all;
    uint32_t *data = (uint32_t *)(g_mod[0].base + g_mod[0].data_off);
    uintptr_t src = (uintptr_t)data;
    prepare(src);
    for (int i = 0; i < 256; ++i) {
        uint32_t a[WORDS], b[WORDS];
        for (int j = 0; j < WORDS; ++j)
            data[j] = a[j] = b[j] = (i * 131u + j) ^ 1138u;
        assert(!add((uintptr_t)a, src, sizeof a));
        assert(!add((uintptr_t)b, src, sizeof b));
        b[i % WORDS] += 1;
        a[(i * 7 + 3) % WORDS] += 3;
        if (i & 1) sync_views();
        assert(!remove_view((uintptr_t)b, src + 4, sizeof b));
        assert(remove_view((uintptr_t)b, src, sizeof b));
        if (i & 2) a[(i * 13 + 2) % WORDS] = 0;
        sync_views();
        assert(remove_view((uintptr_t)a, src, sizeof a));
        assert(!remove_view((uintptr_t)a, src, sizeof a));
        assert(data[i % WORDS] == b[i % WORDS]);
        if (original) memcpy(expected[i], data, sizeof a);
        else assert(!memcmp(expected[i], data, sizeof a));
    }
    uint32_t slots[65];
    for (unsigned i = 0; i < 65; ++i) {
        slots[i] = *data;
        assert(add((uintptr_t)&slots[i], src, 4) == (i < 64 ? 0 : -1));
    }
    if (original) original_teardown(); else dm_exl_teardown();
    for (unsigned i = 0; i < 65; ++i) assert(!remove_view((uintptr_t)&slots[i], src, 4));
}

// The second synthetic module has writable scratch where its read-only
// data would be. Vary both alignment and the number of tail bytes.
static void compare_signatures(void) {
    static const char signature[] = "void exl::util::FindModules()";
    module_t *m = &g_mod[1];
    const size_t page = g_test_rtld_pg, length = sizeof(signature) - 1;
    uint8_t *ro = m->base + page;
    memset(ro, 0, page);
    for (int i = 0; i < 256; ++i) {
        size_t at = (i * 37u) % (page - length);
        memcpy(ro + at, signature, length);
        if (i & 2) ro[at + 4] ^= 1;
        m->data_off = m->ro_off + at + length + (i % 3) - 1;
        original_fake_rtld();
        int expected = original_rtld_base() != 0;
        original_teardown();
        dm_exl_fake_rtld();
        assert((dm_exl_rtld_base() != 0) == expected);
        dm_exl_teardown();
        memset(ro + at, 0, length);
    }
    m->data_off = 2 * page;
}

int exl_compare(void) {
    assert(!pinned_svc_checks());
    assert(dm_exl_process_handle == original_process_handle);
    compare_discovery();
    for (int i = 0; i < 256; ++i) {
        uintptr_t src = (uintptr_t)g_mod[i % 2].base + (i % 20) * 4096u - 4096u;
        uint64_t size = i % 31 ? (uint64_t)(i * 253u) : UINT64_MAX;
        assert(dm_exl_view_source_ok(src, size) == original_view_source_ok(src, size));
    }
    for (int original = 1; original >= 0; --original) {
        regions(original);
        windows(original);
        assert(!dm_exl_rtld_base() && !dm_exl_rtld_size());
    }
    compare_signatures();
    puts("EXL discovery, signatures, query regions, bounds and overlapping views matched 256 trials each. Teardown passed.");
    return 0;
}
