// Synthetic ELF32 headers and relocation tables. Translated code is inert.
// The caller supplies host-only register, call and guest-window fixtures.
static void arm_file(const char *name, const char *suffix, const void *p, size_t n) {
    char path[96];
    snprintf(path, sizeof path, "%s.%s", name, suffix);
    FILE *f = fopen(path, "wb");
    assert(f && fwrite(p, 1, n, f) == n && !fclose(f));
}

static uint32_t arm_symbol(unsigned seed, unsigned module) {
    return 0x800 + 4 * ((seed * 7 + module * 97) % 256);
}

static uint32_t arm_addend(unsigned seed, unsigned index) {
    return (seed * 0x9e3779b9u) ^ (index * 0xa0300ff1u);
}

static void arm_fixture(const char *name, unsigned seed, unsigned module) {
    uint32_t image[1024] = {0};
    uint8_t *bytes = (uint8_t *)image;
    unsigned variant = seed + module;
    uint32_t text = 4 * (8 + variant % 16), init = 0x300 + (variant % 24) * 4;
    image[1] = 0x40;
    memcpy(bytes + 0x40, "MOD0", 4);
    image[0x44 / 4] = 0x40;
    image[0x4c / 4] = 0x1800 + seed - 0x40;

    // Both modules define the shared symbol. A hidden or local definition
    // binds to self. A default export resolves to the first definition.
    static const char *names[] = {"", "shared", "foreign", "private", "weak32", "forced", "host", "strong32"};
    Elf32_Sym syms[8] = {0};
    unsigned pos = 0x280;
    for (unsigned i = 0; i < 8; ++i) {
        unsigned bind = i == 4 || i == 6 ? STB_WEAK : STB_GLOBAL;
        if ((i == 1 && seed % 3 == 1) || i == 3) bind = STB_LOCAL;
        syms[i].st_info = bind << 4;
        syms[i].st_other = i == 1 && seed % 3 == 2 ? 2 : 0;
        syms[i].st_name = pos - 0x280;
        if (i == 1 || (i == 2 && !module) || i == 3 || i == 5) {
            syms[i].st_shndx = 1;
            syms[i].st_value = arm_symbol(seed, module) + i * 4;
        }
        size_t n = strlen(names[i]) + 1;
        memcpy(bytes + pos, names[i], n);
        pos += n;
    }
    memcpy(bytes + 0x200, syms, sizeof syms);
    image[0x184 / 4] = 8;
    Elf32_Rel rel[8];
    for (unsigned i = 0; i < 8; ++i) {
        unsigned type = !i ? R_ARM_RELATIVE : (i + seed) % 2 ? R_ARM_GLOB_DAT : R_ARM_ABS32;
        rel[i] = (Elf32_Rel){0x600 + 4 * i, (i << 8) | type};
        image[0x600 / 4 + i] = arm_addend(seed, i);
    }
    memcpy(bytes + 0x400, rel, sizeof rel);
    Elf32_Rel jump = {0x620, (((seed % 7) + 1) << 8) | R_ARM_JUMP_SLOT};
    memcpy(bytes + 0x500, &jump, sizeof jump);
    uint32_t dyn[][2] = {
        {DT_STRTAB, 0x280}, {DT_SYMTAB, 0x200},
        {DT_REL, 0x400}, {DT_RELSZ, sizeof rel},
        {DT_JMPREL, 0x500}, {DT_PLTRELSZ, sizeof jump},
        {DT_INIT, init}, {DT_FINI, init + 4},
        {DT_INIT_ARRAY, 0x700}, {DT_INIT_ARRAYSZ, (seed % 8) * 4},
        {DT_HASH, (variant & 1) ? 0x180 : 0}, {0, 0},
    };
    memcpy(bytes + 0x80, dyn, sizeof dyn);
    arm_file(name, "bin", image, sizeof image);
    char header[256];
    int n = snprintf(header, sizeof header,
        "# ARCH %x\n# TEXT_END %x\n# IMAGE_SIZE %x\n# FILE_IMAGE_LEN %zx\n# TR_CODE_SIZE 80\n",
        variant & 1 ? 0x32 : 0x20, text, 0x4000 + variant % 3 * 0x10000, sizeof image);
    assert(n > 0 && n < (int)sizeof header);
    arm_file(name, "fixups.tsv", header, (size_t)n);
    uint8_t tr[128];
    memset(tr, (int)(variant + 1), sizeof tr);
    arm_file(name, "tr.bin", tr, sizeof tr);
    uint32_t idx[64] = {ARM32_TR_MAGIC, ARM32_TR_VERSION, text, sizeof tr};
    unsigned k = 4;
    for (unsigned i = 0; i < text; i += 4) idx[k++] = i;
    for (unsigned i = 0; i < variant % 9; ++i) {
        idx[k++] = 2 * i + 1;
        idx[k++] = 4 * (i + 3);
    }
    arm_file(name, "tr.idx", idx, k * sizeof *idx);
}

void loader_arm32(void) {
    const char *names[] = {"arm_a", "arm_b"};
    for (unsigned seed = 0; seed < 224; ++seed) {
        for (unsigned j = 0; j < 2; ++j) arm_fixture(names[j], seed, j);
        load_modules(".", names, 2);
        assert(g_nmod == 2 && g_is_arm32 && desc == &g_mod[1].arm32_desc);
        uint32_t guest = ARM32_MOD_START;
        for (unsigned j = 0; j < 2; ++j) {
            module_t *m = &g_mod[j];
            unsigned variant = seed + j;
            uint32_t init = 0x300 + (variant % 24) * 4;
            assert(m->is_arm32 && m->guest_base32 == guest && m->base == g_guest32_base + guest);
            assert(m->size == (1 + variant % 3) * 0x10000 && m->guest_size == 0x2000);
            assert(m->nsym == 8 && m->init == init && m->fini == init + 4);
            assert(m->init_array == 0x700 && m->init_arraysz == (seed % 8) * 4);
            assert(module_sym(m, "private") == m->base + arm_symbol(seed, j) + 12);
            assert(!module_sym(m, "weak32") && !module_sym(m, "absent"));
            assert(m->arm32_desc.thumb_count == variant % 9 && m->arm32_desc.guest_base == guest);
            assert(m->arm32_desc.text_size == m->text_end && m->arm32_desc.tr_base[0] == variant + 1);
            assert(*(uint32_t *)m->tr_map == guest && m->tr_map_size == 0x8000);
            for (unsigned i = 0; i < variant % 9; ++i)
                assert(arm32_thumb_target(&m->arm32_desc, guest + 2 * i + 1) == m->arm32_desc.tr_base + 4 * (i + 3));
            assert(!arm32_thumb_target(&m->arm32_desc, guest + 31));
            uint32_t local = guest + arm_symbol(seed, j);
            uint32_t first = ARM32_MOD_START + arm_symbol(seed, 0);
            uint32_t via_host = ARM32_HLE_BASE + 4;
            uint32_t values[] = {guest, (seed % 3 ? local : first) + 4, first + 8, local + 12,
                                 0, via_host, via_host, via_host};
            uint32_t *where = (uint32_t *)(m->base + 0x600);
            for (unsigned i = 0; i < 8; ++i) {
                uint32_t add = !i || !((i + seed) % 2) ? arm_addend(seed, i) : 0;
                assert(where[i] == values[i] + add);
            }
            assert(where[8] == values[seed % 7 + 1]);
            printf("arm%u.%u %x %zx %x %x %x %x %x %x %x %x %x\n", seed, j, guest, m->size,
                   where[0], where[1], where[2], where[3], where[4], where[5], where[6], where[7], where[8]);
            guest += (uint32_t)m->size;
        }
        run_module_inits();
        assert(init_addr == ARM32_MOD_START + g_mod[0].init);
        dm_modules_teardown();
        assert(!g_mod && !g_nmod && !g_is_arm32 && !g_guest32_base);
    }
}
