// Synthetic loader layouts, included by checks/loader.c. The same four images
// exercise all three alternate timing pages alongside the shared frame state.
extern uint8_t *dm_fps_state;
extern int dm_fps_step_max;
void dm_fps_state_apply(void);
int dm_fps_cut_active(void);
void dm_modules_teardown(void);

static void layout_image(const char *name) {
    static uint8_t image[0x18000];
    char path[96];
    snprintf(path, sizeof path, "%s.patched.bin", name);
    uint32_t header[] = {0, 0x40}, disp[] = {0xc0, 0, 0x7fc0};
    Elf64_Dyn dyn[] = {{DT_SYMTAB, {0x300}}, {DT_STRTAB, {0x318}}, {0, {0}}};
    memcpy(image, header, sizeof header);
    memcpy(image + 0x40, "MOD0", 4);
    memcpy(image + 0x44, disp, sizeof disp);
    memcpy(image + 0x100, dyn, sizeof dyn);
    memset(image + 0x800, 0xaf, 0x200);
    memset(image + 0x8000, 0x7d, 0xc000);
    FILE *out = fopen(path, "wb");
    assert(out && fwrite(image, 1, sizeof image, out) == sizeof image);
    assert(!fclose(out));
}

static void layout_header(const char *name, unsigned n, unsigned module) {
    static const char *const keys[] = {
        "UE_MALLOC_VT", "UE_MALLOC_SLOT", "UE_MALLOC_OBJ", "UE_MALLOC_CUT",
        "UE_MALLOC_CUT_INSN", "FPS_TARGET_PTR", "LANOIRE_RENDER_SKIP",
        "FPS_TARGET_FIELD", "FPS_LOW_RATE_FLAG", "FPS_INTERVAL_U8",
        "FPS_MODE_U8", "FPS_MODE_I32", "FROMSOFT_FLIPPER_TABLE",
        "FROMSOFT_FLIPPER_COUNT", "NLG_LIMIT_MS", "CRITERION_MODE_OFF",
        "CRITERION_STEP_PTR", "CRITERION_TICKS_OFF", "CRY_MAXFPS",
        "CRY_RENDER_PERIOD", "MONOLITH_INTERVAL", "UE_FIXED_RATE_PTR",
        "UE_FIXED_RATE_FIELD", "UE_FIXED_RATE_FLAG", "UNITY_TARGET_FPS",
        "UNITY_NVN_COUNT", "UNITY_NVN_PERIOD", "UNITY_QS_PTR", "UNITY_QS_IDX",
        "UNITY_QS_ARR", "UNITY_QS_SIZE", "UNITY_QS_VSYNC", "FALLBACK_COUNT",
        "IGNORED_EXTENSION",
    };
    static const char *const timing[] = {
        "FPS_STATE_OFF", "FPS_STARTUP_INTERVAL", "FPS_CUT_MODE", "LIQUID_RENDER_PERIOD"
    };
    char path[96];
    snprintf(path, sizeof path, "%s.fixups.tsv", name);
    FILE *f = fopen(path, "w");
    assert(f);
    unsigned mode = (n + module) % 3, start = (n * 23 + module * 41) % 2045;
    fprintf(f, "# ARCH\t64\n# TEXT_END\t%x\n# RO_OFF\t4000\n# DATA_OFF\t6000\n", 0x2000 + 4 * n);
    fprintf(f, "# KEY_PAGE_OFF\t8000\n# KEY_PAGE_SIZE\t4000\n"
               "# KEY_K18_IDX\t%u\n# KEY_KTLS_IDX\t%u\n# KEY_KTLR_IDX\t%u\n# KEY_KGATE_IDX\t%u\n",
               start, start + 1, start + 2, start + 3);
    if (mode == 0) {
        fputs("# PATCH_OFF\t14000\n", f);
    } else {
        fputs("# PATCH_OFF\t-10000\n# IMAGE_SIZE\t18000\n# FILE_IMAGE_LEN\t8000\n", f);
        if (mode == 2) fputs("# BACK_OFF\t14000\n# BACK_LEN\t4000\n", f);
    }
    fprintf(f, "# %s\tc000\n# CHEAT_STATE_OFF\t10000\n# RENDER_SCALE\t%x\n"
               "# STEP_MAX\t%x\n# FRAME_STEP_120\t%u\n# NATIVE_FPS_BLOCKED\t%u\n"
               "# MOVIE_NATIVE_COLOR_KEYS\t%u\n# FPS_TARGET_F32\t%u\n"
               "# FPS_TARGET_COPIES\t%u\n# UNITY_NVN_SINGLE_VBLANK\t%u\n",
               timing[module], n % 4, n % 6, (n / 7) % 2, n % 11 == 0,
               n % 3, n % 4, n % 6, n % 5);
    fprintf(f, "# BUILD_ID\t%08xABCDEF0123456789abcdef01\n", n);
    for (unsigned i = 0; i < sizeof keys / sizeof *keys; i++)
        fprintf(f, "# %s\t%llx\n", keys[i], 0x1ffffffffULL + 400 * n + 50 * module + i);
    for (unsigned i = 0; i < n % 9; i++)
        fprintf(f, "# UE_CVAR:test%u.%u\t%x\n", n, i, 0x6400 + i * 16);
    for (unsigned i = 0; i < n % 33; i++) {
        unsigned len = 1 + (i + n) % 16;
        fprintf(f, "# ALIAS_CUT\t%x\t", 0x800 + i * 16);
        for (unsigned j = 0; j < len; j++) fprintf(f, "%02x", (n + i + j) % 256);
        fputc('\t', f);
        for (unsigned j = 0; j < len; j++) fputs("aF", f);
        fputc('\n', f);
    }
    assert(!fclose(f));
}

static void layout_env(const char *key, const char *value) {
    assert(!(value ? setenv(key, value, 1) : unsetenv(key)));
}

static void loader_layout(void) {
    static const char *names[] = {"layout", "interval", "cut", "period"};
    static const char *const fps[] = {NULL, "0", "30", "40", "60", "-1", "60xyz"};
    static const char *const scale[] = {NULL, ".5", "0.75", "1", "2", "3", "NaN", ".499", "1x"};
    static const char *const dynamic[] = {NULL, "0", "1", "01", "other"};
    int old_target = game.fps_target;
    uint64_t checksum = 0;
    for (unsigned i = 0; i < 4; i++) layout_image(names[i]);
    for (unsigned n = 0; n < 240; n++) {
        for (unsigned i = 0; i < 4; i++) layout_header(names[i], n, i);
        game.fps_target = (n / 7 % 3) * 30;
        layout_env("DM_FPS_TARGET", fps[n % 7]);
        layout_env("DM_RENDER_SCALE", scale[n % 9]);
        layout_env("DM_DYNAMIC_RESOLUTION", dynamic[n % 5]);
        gate_count = 0;
        if (n % 13) {
            FILE *g = fopen("cut.gates.tsv", "w");
            assert(g);
            fprintf(g, "malformed row\n0x20 spin 0 0\n%x svc %d %x\n", 0x1000 + 4 * n, (int)n - 100, 0xab00 + n);
            assert(!fclose(g));
        } else {
            (void)remove("cut.gates.tsv");
        }
        load_modules(".", names, 4);
        assert(g_nmod == 4 && dm_fps_state == g_mod[0].base + 0xc000);
        assert(dm_fps_step_max == (int)n % 6);
        assert(gate_count == (n % 13 ? 2 : 0));
        if (gate_count) {
            assert(gate_ret == (uintptr_t)g_mod[2].base + 0x1000 + 4 * n && gate_orig == 0xab00 + n);
            assert(!strcmp(gate_kind, "svc") && gate_arg == (int)n - 100);
        }
        dm_fps_state_apply();
        int target = fps[n % 7] ? atoi(fps[n % 7]) : game.fps_target;
        int ticks = n / 7 % 2;
        int effective = target == 40 && !ticks ? 30 : target < 0 ? 0 : target;
        float sc = scale[n % 9] ? strtof(scale[n % 9], NULL) : 1;
        if (n % 9 == 8 || !(sc >= 0.5f && sc <= (n % 4 ? n % 4 : 1))) sc = 1;
        assert(*(float *)dm_fps_state == (float)effective);
        assert(*(float *)(dm_fps_state + 0x10) == sc);
        assert(*(uint32_t *)(dm_fps_state + 0x38) == (ticks ? 120 : 0));
        assert(*(uint32_t *)(dm_fps_state + 0x40) == (n % 5 == 2));
        assert(dm_fps_cut_active() == (n % 11 != 0));
        assert(*(float *)(g_mod[3].base + 0xc000) == 1000.0f / 30);
        for (unsigned i = 0; i < 4; i++) {
            module_t *m = &g_mod[i];
            int fill = (n + i) % 3 == 0 ? 0x7d : 0;
            int interval = target == 60 ? 1 : target == 30 ? 2 : 0;
            if (i == 1) assert(m->base[0xc000] == (n % 11 ? interval : fill));
            if (i == 2) assert(m->base[0xc000] == (n % 11 ? target == 60 : fill));
            assert(!m->base[0x10000] && !m->base[0x10fff] && m->base[0x11000] == fill);
            assert(m->n_ue_cvar == (int)n % 9 && m->n_alias_cut == (int)n % 33);
            assert(m->key_idx[0] == (n * 23 + i * 41) % 2045);
            const uint64_t *slots = (const uint64_t *)(m->base + 0x8000);
            assert(slots[m->key_idx[0]] == g_key18 * 8 && slots[m->key_idx[1]] == g_keytls * 8);
            assert(slots[m->key_idx[2]] == g_keytlr * 8 && slots[m->key_idx[3]] == g_keygate * 8);
            assert(!slots[(m->key_idx[0] + 4) % 2048]);
            // The descriptor range is zero-initialized and contains no addresses.
            const uint8_t *p = (const uint8_t *)m;
            for (size_t j = offsetof(module_t, text_end); j < offsetof(module_t, dyn); j++)
                checksum = checksum * 257 + p[j];
        }
        dm_modules_teardown();
        assert(!dm_fps_state && !dm_fps_step_max && !dm_fps_cut_active());
    }
    layout_env("DM_FPS_TARGET", NULL);
    layout_env("DM_RENDER_SCALE", NULL);
    layout_env("DM_DYNAMIC_RESOLUTION", NULL);
    game.fps_target = old_target;
    printf("loader layout: 240 sessions, 960 modules, %016llx\n", (unsigned long long)checksum);
}
