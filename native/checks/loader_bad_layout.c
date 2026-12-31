// Run one malformed fixups header per subprocess. Each must reach a specific
// loader fatal error before any guest instructions could run.
static void fixture_bad_layout(int id) {
    static const char *const suffix[] = {
        "not a fixups row\n",
        "# PATCH_OFF\t0\n",
        "# KEY_PAGE_OFF\t8001\n",
        "# KEY_PAGE_SIZE\t2000\n",
        "# PATCH_OFF\t-4000\n",
        "# BACK_OFF\t14000\n# BACK_LEN\t4000\n",
        "# DATA_OFF\t3000\n",
        "# ALIAS_CUT\t820\t000\t010\n",
        "# ALIAS_CUT\t820\t0001\t01\n",
        "# ALIAS_CUT\t820\tG1\t01\n",
        "# ALIAS_CUT\t820\t10\t+1\n",
        "# UE_CVAR:12345678901234567890123456789012\t6000\n",
        "# ARCH\t32\n",
        "# ARCH\t20\n# TR_CODE_SIZE\t80\n# IMAGE_SIZE\t18000\n"
        "# FILE_IMAGE_LEN\t8000\n# FPS_CUT_MODE\t10000\n",
        "# KEY_PAGE_OFF\t18000\n",
        "# FPS_STATE_OFF\t8000\n",
        "# FPS_STATE_OFF\t18000\n",
        "# CHEAT_STATE_OFF\tc000\n",
        "# CHEAT_STATE_OFF\t10008\n",
        "# CHEAT_STATE_OFF\t18000\n",
        "# FPS_STARTUP_INTERVAL\tc000\n",
        "# FPS_STATE_OFF\t0\n# FPS_CUT_MODE\tc000\n# LIQUID_RENDER_PERIOD\tc000\n",
        "# FPS_STATE_OFF\t0\n# LIQUID_RENDER_PERIOD\t8000\n",
        "# FPS_STATE_OFF\t0\n# CHEAT_STATE_OFF\t0\n# FPS_STARTUP_INTERVAL\t10000\n",
    };
    assert(id > 0 && (size_t)id <= sizeof suffix / sizeof *suffix);
    const char *name = "badlayout";
    layout_image(name);
    layout_header(name, 0, 0);
    FILE *out = fopen("badlayout.fixups.tsv", "a");
    assert(out && fputs(suffix[id - 1], out) >= 0);
    assert(!fclose(out));
    load_modules(".", &name, 1);
    assert(!"malformed layout was accepted");
}
