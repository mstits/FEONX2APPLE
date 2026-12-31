// SPDX-License-Identifier: MIT
// Compare both Mach-O tables from one binary, one fresh process and private
// working directory per suite and side. No title or user data is necessary.
#define dm_system_dir reference_system_dir
#define dm_save_title reference_save_title
#define dm_fs_commit_count reference_commit_count
#define dm_fs_snapshot_committed reference_snapshot
#define dm_fs_teardown reference_teardown
#include "hle_fs.c"
#undef dm_system_dir
#undef dm_save_title
#undef dm_fs_commit_count
#undef dm_fs_snapshot_committed
#undef dm_fs_teardown
#include <assert.h>
#include <sys/file.h>
#include <stddef.h>

extern const char *dm_system_dir(char *, size_t);
extern const char *dm_save_title(void);
extern uint64_t dm_fs_commit_count(void);
extern int dm_fs_snapshot_committed(const char *, const char *);
extern void dm_fs_teardown(void);

_Static_assert(offsetof(dm_game_t, program_id) == 32, "game profile program ID");
struct dm_flags g_flag;
uint64_t g_t0_ns;
uint64_t now_ns(void) { return 0; }
static void (*before_read)(void);
void dm_guest_write_prepare(void *addr, size_t len) {
    if (before_read) before_read();
}
int dm_account_preselected_user(void) { return 0; }
int dm_account_user(const void *uid) {
    int n = dm_uid_user(uid);
    return n <= 1 ? n : -1;
}
int dm_account_save_dir(char *out, size_t n, const char *base, int user) {
    int k = strlen(base);
    while (k > 1 && base[k - 1] == '/') --k;
    int used = user ? snprintf(out, n, "%.*s_user%d", k, base, user+1) : snprintf(out, n, "%.*s", k, base);
    return used < 0 || (size_t)used >= n ? -1 : 0;
}
static int sync_calls[2], discarded;
int save_store_acquire(const char *base) { return SS_LOCK_OK; }
int save_sync_mount_user(const char *save, const char *title, int user, int choice) { return 0; }
void save_sync_committed_user(int user) { assert(user == 0 || user == 1); ++sync_calls[user]; }
int ss_snapshot_committed_unlocked(const char *save, const char *snap) {
    assert(!strcmp(save, "primary"));
    if (!strcmp(snap, "fail")) { errno = ENOSPC; return -1; }
    return clonefile(save, snap, 0);
}
void ss_discard_snapshot(const char *snap) {
    assert(errno == ENOSPC && !strcmp(snap, "fail"));
    ++discarded;
    errno = EIO;
}
extern int g_nfail, g_lasterr;
#define ORIGINAL(name) &hle_force_h_fs_##name
extern const hle_force_ent feo_fs_services[77];
static const hle_force_ent *const original[] = {
    ORIGINAL(QueryRomCache),
    ORIGINAL(MountRom),
    ORIGINAL(QueryAocCache),
    ORIGINAL(MountAoc),
    ORIGINAL(QuerySysDataCache),
    ORIGINAL(MountSysData),
    ORIGINAL(IsMounted),
    ORIGINAL(IsPathMounted),
    ORIGINAL(GetPathLengthMax),
    ORIGINAL(GetEntryNameLengthMax),
    ORIGINAL(GetUtf16PathLengthMax),
    ORIGINAL(GetUtf16EntryNameLengthMax),
    ORIGINAL(MountTemp),
    ORIGINAL(MountSdCard),
    ORIGINAL(MountSdCardDebug),
    ORIGINAL(IsSdCardInserted),
    ORIGINAL(OpenCacheList),
    ORIGINAL(ReadCacheList),
    ORIGINAL(CloseCacheList),
    ORIGINAL(CreateCache),
    ORIGINAL(MountCache),
    ORIGINAL(DeleteCache),
    ORIGINAL(MountCache0),
    ORIGINAL(SaveSize),
    ORIGINAL(SaveSizeMax),
    ORIGINAL(CacheMax),
    ORIGINAL(CacheSize),
    ORIGINAL(FreeSpace),
    ORIGINAL(ExtendSave),
    ORIGINAL(EnsureSave),
    ORIGINAL(SaveExisting),
    ORIGINAL(SaveExists),
    ORIGINAL(MountSaveRO),
    ORIGINAL(MountSave),
    ORIGINAL(MountDeviceSave),
    ORIGINAL(DeviceSaveSize),
    ORIGINAL(ExtendDeviceSave),
    ORIGINAL(RestoreFlag),
    ORIGINAL(Commit),
    ORIGINAL(CommitList),
    ORIGINAL(CommitOpt),
    ORIGINAL(CommitSaveData),
    ORIGINAL(Unmount),
    ORIGINAL(OpenFile),
    ORIGINAL(ReadFile),
    ORIGINAL(WriteFile),
    ORIGINAL(GetFileSize),
    ORIGINAL(SetFileSize),
    ORIGINAL(FlushFile),
    ORIGINAL(CloseFile),
    ORIGINAL(GetFileOpenMode),
    ORIGINAL(CreateFile),
    ORIGINAL(DeleteFile),
    ORIGINAL(CreateDirectory),
    ORIGINAL(DeleteDirRec),
    ORIGINAL(CleanDirRec),
    ORIGINAL(EnableGlobalCache),
    ORIGINAL(EnableFileCache),
    ORIGINAL(DisableFileCache),
    ORIGINAL(DisableGlobalCache),
    ORIGINAL(DeleteDir),
    ORIGINAL(RenameFile),
    ORIGINAL(RenameDir),
    ORIGINAL(GetEntryType),
    ORIGINAL(OpenDirectory),
    ORIGINAL(ReadDirectory),
    ORIGINAL(CloseDirectory),
    ORIGINAL(MountRom1),
    ORIGINAL(MountRomIdx),
    ORIGINAL(QueryRomCacheIdx),
    ORIGINAL(ReadFileExact),
    ORIGINAL(ReadFileOpt),
    ORIGINAL(ReadFileExactOpt),
    ORIGINAL(DirCount),
    ORIGINAL(SetPrio),
    ORIGINAL(AccessLogMask),
    ORIGINAL(AccessLog)
};

static int candidate;
static const hle_force_ent *method(const hle_force_ent *entry) {
    if (!candidate) return entry;
    for (size_t i=0; i < sizeof original / sizeof *original; ++i)
        if (entry == original[i]) return feo_fs_services + i;
    abort();
}
#define FS(name) ((__typeof__(&h_fs_##name))method(ORIGINAL(name))->fn)
#define dm_system_dir (candidate ? dm_system_dir : reference_system_dir)
#define dm_save_title (candidate ? dm_save_title : reference_save_title)
#define dm_fs_commit_count (candidate ? dm_fs_commit_count : reference_commit_count)
#define dm_fs_snapshot_committed (candidate ? dm_fs_snapshot_committed : reference_snapshot)
#define dm_fs_teardown (candidate ? dm_fs_teardown : reference_teardown)
// Plain synthetic ARH1 with two leaves "/ab" and "/b", a partial final
// strings word, nonsequential IDs and a permuted table. No game data.
static void arc_u32(uint8_t *p, uint32_t value) { memcpy(p, &value, 4); }
static void arc_u64(uint8_t *p, uint64_t value) { memcpy(p, &value, 8); }
static void arc_put(const char *file, const void *bytes, size_t len) {
    FILE *f = fopen(file, "wb");
    assert(f && fwrite(bytes, 1, len, f) == len && !fclose(f));
}
static void arc_index(uint8_t *d, unsigned i) {
    memset(d, 0, 176);
    memcpy(d, "arh1", 4);
    arc_u32(d+8, 8); arc_u32(d+12, 48); arc_u32(d+16, 13);
    arc_u32(d+20, 64); arc_u32(d+24, 64);
    arc_u32(d+28, 128); arc_u32(d+32, 2); arc_u32(d+36, 0xf3f35353u);
    d[49] = 'b'; arc_u32(d+51, 73+i); arc_u32(d+56, 0);
    memset(d+64, 0xff, 64);
    arc_u32(d+64, '/'^1); arc_u32(d+72, 100); arc_u32(d+76, 0);
    arc_u32(d+104, (uint32_t)-1); arc_u32(d+108, 1);
    arc_u32(d+112, (uint32_t)-7); arc_u32(d+116, 1);
    arc_u32(d+144, 2); arc_u32(d+148, 0);
    arc_u32(d+164, 9); arc_u32(d+168, 3); arc_u32(d+172, 73+i);
}

static void test_archive(void) {
    enum { N = 40 };
    uint8_t idx[176], base[48], mod[48], data[256];
    char file[128];
    uint64_t handles[N];
    size_t got;
    int64_t size;
    assert(!mkdir("archives", 0700) && !mkdir("archives/97", 0700));
    assert(!mkdir("archives/mod", 0700) && !mkdir("archives/other", 0700));
    assert(!setenv("DM_AOC_DIR", "archives", 1));
    assert(!setenv("DM_AOC_OVERLAY_97", "archives/mod///::archives/mod", 1));
    assert(!setenv("DM_ROMFS_OVERLAY", "archives/other", 1));
    for (unsigned i = 0; i < N; ++i) {
        arc_index(idx, i);
        memset(base, i+1, sizeof base);
        memset(mod, i+128, sizeof mod);
        snprintf(file, sizeof file, "archives/97/%u", i); assert(!mkdir(file, 0700));
        snprintf(file, sizeof file, "archives/mod/%u", i); assert(!mkdir(file, 0700));
        snprintf(file, sizeof file, "archives/other/%u", i); assert(!mkdir(file, 0700));
        snprintf(file, sizeof file, "archives/97/%u/f.arh", i); arc_put(file, idx, sizeof idx);
        snprintf(file, sizeof file, "archives/97/%u/f.ard", i); arc_put(file, base, i);
        snprintf(file, sizeof file, "archives/mod/%u/AB", i);
        if (i == 7) {
            arc_put("archives/mod/link-target", mod, i+1);
            assert(!symlink("../link-target", file));
        } else {
            arc_put(file, mod, i+1);
        }
        snprintf(file, sizeof file, "archives/other/%u/ab", i); arc_put(file, "ignored", 7);
        snprintf(file, sizeof file, "archives/other/%u/b", i); arc_put(file, "second", 6);
        if (i % 5 == 0) {
            snprintf(file, sizeof file, "archives/97/%u/b", i); arc_put(file, "loose", 5);
        }
    }
    // More invalid indexes than the negative ring holds.
    for (unsigned i = 0; i < 80; ++i) {
        arc_index(idx, i);
        arc_u32(idx+12+4*(i%6), UINT32_MAX-i);
        snprintf(file, sizeof file, "archives/97/bad%u.arh", i); arc_put(file, idx, sizeof idx);
        snprintf(file, sizeof file, "archives/97/bad%u.ard", i); arc_put(file, "base", 4);
    }
    assert(!FS(MountAoc)("arc", 97, NULL, 0));
    uint64_t h;
    for (unsigned i = 0; i < 80; ++i) {
        snprintf(file, sizeof file, "arc:/bad%u.ard", i);
        assert(!FS(OpenFile)(&h, file, 1) && !FS(ReadFile)(&got, h, 0, data, sizeof data));
        assert(got == 4 && !memcmp(data, "base", 4));
        FS(CloseFile)(h);
    }
    assert(FS(OpenFile)(&h, "arc:/1/f.ard", 2));
    for (unsigned i = 0; i < N; ++i) {
        unsigned a = (i+15)&~15u;
        unsigned b = (a+i+16)&~15u;
        snprintf(file, sizeof file, "arc:\\%u\\f.arh", i);
        assert(!FS(OpenFile)(&h, file, 1) && (h >> 61) == 1);
        assert(!FS(ReadFile)(&got, h, 0, data, sizeof data));
        arc_index(idx, i);
        arc_u64(idx+152, a); arc_u32(idx+160, i+1); arc_u32(idx+164, 0); arc_u32(idx+168, 1);
        if (i%5 != 0) {
            arc_u64(idx+128, b); arc_u32(idx+136, 6); arc_u32(idx+144, 0);
        }
        assert(got == sizeof idx && !memcmp(data, idx, got));
        FS(CloseFile)(h);
        snprintf(file, sizeof file, "arc:/%u/f.ard", i);
        assert(!FS(OpenFile)(&handles[i], file, 1));
        assert(FS(GetFileOpenMode)(handles[i]) == 1 && FS(GetFileOpenMode)(h) == 0);
        assert(FS(GetFileSize)(&size, h) && FS(ReadFile)(&got, h, 0, data, 4) && got == 0);
    }
    // More live handles than either LRU can hold. Reads span the base,
    // alignment gaps and both replacements before and after unmount.
    for (unsigned round = 0; round < 320; ++round) {
        if (round == 160) FS(Unmount)("arc");
        unsigned i = round*17%N, a = (i+15)&~15u, b = (a+i+16)&~15u;
        unsigned len = i%5 ? b+6 : a+i+1;
        uint8_t expected[256] = {0};
        memset(expected, i+1, i);
        memset(expected+a, i+128, i+1);
        memcpy(expected+b, "second", 6);
        int off = round < N ? 0 : (int)((round*13) % (len+11))-2;
        unsigned n = round < N ? 256 : round*7%131;
        unsigned want = off < 0 || (unsigned)off >= len ? 0 : len-(unsigned)off;
        if (want > n) want = n;
        assert(!FS(GetFileSize)(&size, handles[i]) && size == len);
        memset(data, 0xcc, sizeof data);
        assert(!FS(ReadFile)(&got, handles[i], off, data, n));
        assert(got == want && (!got || !memcmp(data, expected+off, got)) && data[got] == 0xcc);
        printf("arc %u %u %d %u %zu %02x\n", round, i, off, n, got, data[0]);
    }
    for (unsigned i = 0; i < N; ++i) FS(CloseFile)(handles[i]);
    assert(!unsetenv("DM_AOC_OVERLAY_97"));
    assert(!FS(MountAoc)("arc", 97, NULL, 0));
    assert(!FS(OpenFile)(&h, "arc:/1/f.ard", 1));
    assert(!FS(ReadFile)(&got, h, 16, data, 7) && got == 7 && !memcmp(data, "ignored", 7));
    FS(CloseFile)(h);
    FS(Unmount)("arc");
    assert(!unsetenv("DM_ROMFS_OVERLAY"));

    // A synthetic image has the archive and index at different nonzero
    // offsets. Use a numeric overlay order that differs from lexical order.
    uint8_t image[338] = {0};
    memcpy(image, "DMROMFS1", 8);
    arc_u64(image+8, 256); arc_u64(image+16, 82); arc_u64(image+24, 3);
    memcpy(image+41, "first", 5);
    arc_index(image+79, 2);
    arc_u64(image+256, 1); arc_u64(image+264, 2);
    arc_u64(image+280, 41); arc_u64(image+288, 5);
    image[300] = 5; image[302] = 1;
    arc_u64(image+304, 79); arc_u64(image+312, 176); arc_u32(image+320, 5);
    image[324] = 5; image[326] = 1;
    memcpy(image+328, "f.ardf.arh", 10);
    arc_put("archives/98.img", image, sizeof image);
    assert(!mkdir("archives/image", 0700) && !mkdir("archives/later", 0700));
    arc_put("archives/image/ab", "selected", 8);
    arc_put("archives/later/ab", "wrong", 5);
    arc_put("archives/later/b", "", 0);
    assert(!symlink(".", "archives/image/loop"));
    assert(!setenv("DM_AOC_OVERLAY_103", "archives/later", 1));
    assert(!setenv("DM_AOC_OVERLAY_11", "archives/image", 1));
    assert(!FS(MountAoc)("imgvf", 98, NULL, 0));
    assert(!FS(OpenFile)(&h, "imgvf:/f.ard", 1) && (h >> 61) == 1);
    assert(!FS(GetFileSize)(&size, h) && size == 24);
    FS(Unmount)("imgvf");
    assert(!FS(ReadFile)(&got, h, 0, data, sizeof data) && got == 24);
    assert(!memcmp(data, "first", 5) && !memcmp(data+16, "selected", 8));
    assert(!truncate("archives/image/ab", 3));
    assert(!FS(ReadFile)(&got, h, 14, data, 10) && got == 5);
    assert(!memcmp(data, "\0\0sel", 5));
    FS(CloseFile)(h);
    // A custom whole index must suppress member edits on its partner.
    assert(!mkdir("archives/full", 0700));
    arc_put("archives/full/f.arh", "index", 5);
    assert(!setenv("DM_AOC_OVERLAY_98", "archives/full", 1));
    assert(!FS(MountAoc)("imgvf", 98, NULL, 0));
    assert(!FS(OpenFile)(&h, "imgvf:/f.ard", 1));
    assert(!FS(ReadFile)(&got, h, 0, data, sizeof data) && got == 5 && !memcmp(data, "first", 5));
    FS(CloseFile)(h);
    FS(Unmount)("imgvf");
    assert(!unsetenv("DM_AOC_OVERLAY_98") && !unsetenv("DM_AOC_OVERLAY_11"));
    assert(!unsetenv("DM_AOC_OVERLAY_103") && !unsetenv("DM_AOC_DIR"));
}

// Directory streams, image cursors and merged overlays. The transcript includes
// every name, type and size in delivery order, including pagination boundaries.
static void dirs_file(const char *name, const char *contents) {
    FILE *f = fopen(name, "wb");
    assert(f && fputs(contents, f) >= 0 && !fclose(f));
}

static void dirs_image(void) {
    // /d contains an empty directory and sorted file names, including a
    // prefix of another name and the longest representable guest name.
    enum { files = 48, entries = files + 6 };
    img_ent index[entries] = {
        {1, 1, 0, 0, 0, 0}, {2, entries - 2, 0, 1, 0, 0},
        {32, 2, 1, 1, 1, 0}, {32, 3, 2, 2, 1, 0}, {entries, 0, 4, 1, 0, 0}
    };
    char names[5 + files * 3 + 768] = "daaab";
    for (int i = 0; i < files; i++) {
        int off = 5 + 3 * i;
        assert(snprintf(names + off, 4, "f%02d", i) == 3);
        index[5 + i] = (img_ent){32, i + 1, off, 3, 1, 0};
    }
    memset(names + 5 + files * 3, 'z', 768);
    index[entries-1] = (img_ent){32, 0, 5 + files * 3, 768, 1, 0};
    char data[files] = {0};
    uint64_t header[3] = {32 + sizeof data, sizeof index + sizeof names, entries};
    FILE *f = fopen("dirs/test.img", "wb");
    assert(f && fwrite("DMROMFS1", 8, 1, f) == 1);
    assert(fwrite(header, sizeof header, 1, f) == 1 && fwrite(data, sizeof data, 1, f) == 1);
    assert(fwrite(index, sizeof index, 1, f) == 1 && fwrite(names, sizeof names, 1, f) == 1);
    assert(!fclose(f));
}

static void dirs_round(const char *p, int mode, int page) {
    uint64_t h = 0;
    int64_t total = -1, got = -1, n = 0;
    assert(!FS(OpenDirectory)(&h, p, mode) && h && !(h & 7));
    assert(!FS(DirCount)(&total, h) && total >= 0 && total < 128);
    printf("dir %s %d %d %lld", p, mode, page, (long long)total);
    assert(!FS(ReadDirectory)(&got, NULL, h, 0) && !got);
    assert(!FS(ReadDirectory)(&got, NULL, h, -1) && !got);
    DirectoryEntry batch[20];
    do {
        memset(batch, 0xa5, sizeof batch);
        assert(!FS(ReadDirectory)(&got, batch, h, page) && got >= 0 && got <= page);
        int64_t current = -1;
        assert(!FS(DirCount)(&current, h) && current == total);
        assert(n + got <= total);
        printf(" |%lld", (long long)got);
        for (int64_t j = 0; j < got; j++) {
            DirectoryEntry *e = &batch[j];
            size_t len = strnlen(e->name, sizeof e->name);
            assert(len && len <= 0x300 && strncmp(e->name, ".dm-case-", 9));
            assert((e->type == 1 && (mode & 2)) || (!e->type && (mode & 1) && !e->size));
            DirectoryEntry clean = {0};
            memcpy(clean.name, e->name, len);
            clean.type = e->type;
            clean.size = e->size;
            assert(!memcmp(e, &clean, sizeof clean));
            if (!strcmp(e->name, "f05") && p[1] == 'm') assert(e->size == 7);
            printf(" %s/%d/%lld", e->name, e->type, (long long)e->size);
        }
        for (size_t j = got * sizeof batch[0]; j < sizeof batch; j++) {
            assert(((const unsigned char *)batch)[j] == 0xa5);
        }
        n += got;
    } while (got);
    assert(n == total);
    assert(!FS(ReadDirectory)(&got, batch, h, 1) && !got);
    FS(CloseDirectory)(h);
    putchar('\n');
}

extern void *(*t_guest_sym)(const char *);
static uint64_t dirs_sdk_handle;
static int dirs_sdk_closed, dirs_missing;
static int dirs_mounted(const char *name) { return !strcmp(name, "dvirt"); }
static Result dirs_open(uint64_t *h, const char *p, int mode) {
    if (strcmp(p, "dvirt:/ok")) return RES_PATH_NOT_FOUND;
    *h = dirs_sdk_handle = 0x7000000000ull + (uint64_t)mode * 16;
    return RES_OK;
}
static Result dirs_count(int64_t *out, uint64_t h) {
    assert(h == dirs_sdk_handle);
    *out = (int64_t)(h >> 4) & 255;
    return RES_OK;
}
static Result dirs_read(int64_t *n, DirectoryEntry *e, uint64_t h, int64_t max) {
    assert(h == dirs_sdk_handle && max > 0);
    *n = 1;
    memset(e, 0, sizeof *e);
    strcpy(e->name, "virtual");
    e->type = ENT_FILE;
    e->size = max;
    return RES_OK;
}
static void dirs_close(uint64_t h) { assert(h == dirs_sdk_handle); dirs_sdk_closed++; }
static void *dirs_sym(const char *s) {
    if (!strcmp(s, "_ZN2nn2fs9IsMountedEPKc")) return (void *)dirs_mounted;
    if (!strcmp(s, "_ZN2nn2fs13OpenDirectoryEPNS0_15DirectoryHandleEPKci")) return (void *)dirs_open;
    if (!strcmp(s, "_ZN2nn2fs14CloseDirectoryENS0_15DirectoryHandleE")) return (void *)dirs_close;
    if (dirs_missing) return NULL;
    if (!strcmp(s, "_ZN2nn2fs22GetDirectoryEntryCountEPlNS0_15DirectoryHandleE")) return (void *)dirs_count;
    if (!strcmp(s, "_ZN2nn2fs13ReadDirectoryEPlPNS0_14DirectoryEntryENS0_15DirectoryHandleEl")) return (void *)dirs_read;
    return NULL;
}
static void dirs_virtual(void) {
    void *(*saved)(const char *) = t_guest_sym;
    t_guest_sym = dirs_sym;
    uint64_t h = 0;
    assert(FS(OpenDirectory)(&h, "dvirt:/bad", 1) == RES_PATH_NOT_FOUND && !h);
    DirectoryEntry e[4];
    for (int i = 0; i < 256; i++) {
        int64_t n = -1, page = 1 + i % 4;
        assert(!FS(OpenDirectory)(&h, "dvirt:/ok", i) && h == dirs_sdk_handle);
        if (i == 100) {
            dirs_missing = 1;
            assert(FS(DirCount)(&n, h) == RES_FAIL && n == -1);
            assert(FS(ReadDirectory)(&n, e, h, page) == RES_FAIL && n == -1);
            dirs_missing = 0;
        }
        assert(!FS(DirCount)(&n, h) && n == i);
        assert(!FS(ReadDirectory)(&n, e, h, page) && n == 1 && !strcmp(e->name, "virtual") && e->size == page);
        FS(CloseDirectory)(h);
        assert(dirs_sdk_closed == i + 1);
    }
    t_guest_sym = saved;
}

static void test_dirs(void) {
    dirs_virtual();
    const char *folders[] = {
        "dirs", "dirs/base", "dirs/base/d", "dirs/base/d/b",
        "dirs/ov1", "dirs/ov1/d", "dirs/ov1/d/f03",
        "dirs/ov2", "dirs/ov2/d", "dirs/base/rename", "dirs/base/badx"
    };
    for (size_t i = 0; i < sizeof folders / sizeof *folders; i++) assert(!mkdir(folders[i], 0755));
    dirs_file("dirs/base/d/a", "base");
    dirs_file("dirs/base/d/f05", "no");
    dirs_file("dirs/base/d/.dm-case-1", "case");
    assert(!setxattr("dirs/base/d/.dm-case-1", FS_GUEST_NAME, "A", 1, 0, XATTR_NOFOLLOW));
    assert(!symlink("a", "dirs/base/d/link"));
    assert(!symlink("b", "dirs/base/d/other"));
    assert(!symlink("absent", "dirs/base/d/broken"));
    dirs_file("dirs/base/rename/live", "open");
    dirs_file("dirs/base/badx/.dm-case-99", "bad");
    char oversized[769];
    memset(oversized, 'x', sizeof oversized);
    assert(!setxattr("dirs/base/badx/.dm-case-99", FS_GUEST_NAME, oversized, sizeof oversized, 0, XATTR_NOFOLLOW));
    dirs_file("dirs/ov1/d/a", "override");
    dirs_file("dirs/ov1/d/b", "new file");
    dirs_file("dirs/ov1/d/f05", "winning");
    dirs_file("dirs/ov2/d/f05", "loser");
    dirs_file("dirs/ov2/d/extra", "");
    dirs_image();

    const char *mounts[] = {"df", "di", "dmf", "dmi"};
    const char *paths[] = {"/d", "/tmp/../d", "\\d\\..\\d", "///./d//"};
    const int pages[] = {1, 2, 7, 19};
    for (int i = 0; i < 4; i++) {
        setenv("DM_ROMFS", (i & 1) ? "dirs/test.img" : "dirs/base", 1);
        if (i & 2) setenv("DM_ROMFS_OVERLAY", "dirs/ov1::dirs/ov2", 1);
        else unsetenv("DM_ROMFS_OVERLAY");
        assert(!FS(MountRom)(mounts[i], NULL, 0));
        for (int s = 0; s < 4; s++) {
            char p[64];
            snprintf(p, sizeof p, "%s:%s", mounts[i], paths[s]);
            for (int mode = 0; mode < 4; mode++) {
                for (int j = 0; j < 4; j++) dirs_round(p, mode, pages[j]);
            }
        }
    }
    unsetenv("DM_ROMFS_OVERLAY");
    unsetenv("DM_ROMFS");
    uint64_t h = 0xfeed;
    const char *bad[] = {"df:/../d", "di:/d/a", "df:/d/f05", "dmi:/missing", "dmf:/d/../.."};
    for (size_t j = 0; j < sizeof bad / sizeof *bad; j++) {
        assert(FS(OpenDirectory)(&h, bad[j], 3) == 0x202 && h == 0xfeed);
    }
    assert(FS(OpenDirectory)(&h, NULL, 3) == RES_FAIL && h == 0xfeed);
    int64_t n = -1;
    assert(FS(ReadDirectory)(&n, NULL, 0, 1) == RES_FAIL && n == 0);
    FS(CloseDirectory)(0);

    // Alias lookup failed after the slot was zeroed. No entry was delivered.
    DirectoryEntry damaged, cleared = {0};
    memset(&damaged, 0xa5, sizeof damaged);
    assert(!FS(OpenDirectory)(&h, "df:/badx", 3));
    assert(FS(ReadDirectory)(&n, &damaged, h, 1) == RES_FAIL && n == 0);
    assert(!memcmp(&damaged, &cleared, sizeof cleared));
    FS(CloseDirectory)(h);

    // The original descriptor still works after a rename. Count opens a fresh
    // stream at the old path and must leave its output untouched on failure.
    assert(!FS(OpenDirectory)(&h, "df:/rename", 3));
    assert(!rename("dirs/base/rename", "dirs/base/moved"));
    n = -1;
    assert(FS(DirCount)(&n, h) == 0x202 && n == -1);
    DirectoryEntry e;
    assert(!FS(ReadDirectory)(&n, &e, h, 1) && n == 1 && e.size == 4 && !strcmp(e.name, "live"));
    FS(CloseDirectory)(h);
}

// Darwin ABI used by the Rust GetFileSize handler.
_Static_assert(sizeof(struct stat) == 144 && __builtin_offsetof(struct stat, st_size) == 96, "arm64 stat layout");

// Compare each line as soon as a read returns, before teardown flushes any
// buffered output. Only the boot-relative timestamp varies between runs.
static void check_io_log(FILE *log, const void *dst, const uint8_t *expected, size_t off, size_t count) {
    char line[256], suffix[256];
    uint64_t hash = UINT64_C(0xcbf29ce484222325);
    for (size_t i = 0; i < count; ++i) hash = (hash ^ expected[off + i]) * UINT64_C(0x100000001b3);
    snprintf(suffix, sizeof suffix, "\tio:/probe\t%zu\t%zu\t%p\t%016llx\n", off, count, dst, (unsigned long long)hash);
    assert(fgets(line, sizeof line, log));
    char *start = strchr(line, '\t');
    assert(start && !strcmp(start, suffix));
}

static void test_io(void) {
    char *old_temp = getenv("DM_TEMP") ? strdup(getenv("DM_TEMP")) : NULL;
    assert(!mkdir("fs_io", 0700));
    assert(!setenv("DM_FSLOG", "fs_io/reads.tsv", 1));
    assert(!setenv("DM_FSLOG_HASH", "1", 1));
    FILE *log = NULL;
    assert(!setenv("DM_TEMP", "fs_io", 1));
    assert(!FS(MountTemp)("io"));
    if (old_temp) {
        assert(!setenv("DM_TEMP", old_temp, 1));
        free(old_temp);
    } else {
        assert(!unsetenv("DM_TEMP"));
    }

    const char *name = "io:/probe";
    FILE *file = fopen("fs_io/probe", "wb");
    assert(file && !fclose(file));
    uint64_t h = 0;
    uint8_t src[257], expect[512], dst[512];
    size_t got = 19;
    int64_t len = -1;
    assert(FS(OpenFile)(&h, "io:/", MODE_READ) == RES_PATH_NOT_FOUND);
    assert(FS(OpenFile)(&h, "io:/absent", MODE_READ) == RES_PATH_NOT_FOUND);
    assert(FS(ReadFile)(&got, 0, 0, dst, 1) == RES_FAIL && !got);
    assert(FS(GetFileSize)(&len, 0) == RES_FAIL && len == -1);
    assert(FS(SetFileSize)(0, 2) == RES_FAIL && FS(WriteFile)(0, 0, dst, 1, NULL) == RES_FAIL);
    assert(FS(GetFileOpenMode)(0) == 0 && !FS(FlushFile)(0));
    FS(CloseFile)(0);

    for (unsigned i = 0; i < 256; ++i) {
        int mode = (int[]){2, 3, 4, 5, 6, 7}[i % 6];
        size_t n = (i * 41) % sizeof src, at = (i * 13) % 91, keep = (i * 19) % 383;
        for (size_t j = 0; j < sizeof src; ++j) src[j] = (uint8_t)(i * 43 + j * 151);
        memset(expect, 0, sizeof expect);
        memcpy(expect + at, src, n);
        uint32_t opt = i & 1;
        assert(!FS(OpenFile)(&h, name, mode) && h && !(h & 15));
        if (!log) {
            log = fopen("fs_io/reads.tsv", "r");
            assert(log);
        }
        h |= i & 7; // low bits are available to the caller
        assert(FS(GetFileOpenMode)(h) == mode);
        assert(!FS(SetFileSize)(h, 0));
        assert(!FS(SetFileSize)(h, 64));
        assert(!FS(WriteFile)(h, at, src, n, &opt));
        assert(!FS(FlushFile)(h));
        assert(!FS(GetFileSize)(&len, h));
        assert(len == (int64_t)(n && at + n > 64 ? at + n : 64));
        assert(!FS(SetFileSize)(h, keep));
        FS(CloseFile)(h);
        assert(!FS(GetFileOpenMode)(h));

        assert(!FS(OpenFile)(&h, name, MODE_READ));
        assert(!FS(GetFileSize)(&len, h) && len == (int64_t)keep);
        size_t off = (i * 7) % 199, want = (i * 101) % 401;
        size_t available = keep > off ? keep - off : 0;
        size_t take = available < want ? available : want;
        got = SIZE_MAX;
        memset(dst, 0x5a, sizeof dst);
        Result r = i & 1 ? FS(ReadFile)(&got, h, off, dst, want)
                         : FS(ReadFileOpt)(&got, h, off, dst, want, &opt);
        assert(!r && got == take && !memcmp(dst, expect + off, got) && dst[got] == 0x5a);
        check_io_log(log, dst, expect, off, take);
        memset(dst, 0x6b, sizeof dst);
        r = i & 2 ? FS(ReadFileExact)(h, off, dst, want)
                  : FS(ReadFileExactOpt)(h, off, dst, want, &opt);
        assert(r == (take == want ? RES_OK : RES_FAIL));
        assert(!memcmp(dst, expect + off, take) && dst[take] == 0x6b);
        check_io_log(log, dst, expect, off, take);
        assert(!FS(ReadFileExact)(h, 0, dst, keep) && !memcmp(dst, expect, keep));
        check_io_log(log, dst, expect, 0, keep);
        if (!(i % 32)) {
            got = 7;
            assert(FS(ReadFile)(&got, h, -1, dst, 1) == RES_FAIL && got == 7);
            assert(FS(WriteFile)(h, 0, src, 1, NULL) == RES_FAIL);
            assert(FS(SetFileSize)(h, 1) == RES_FAIL);
        }
        FS(CloseFile)(h);
    }
    assert(fgetc(log) == EOF && !ferror(log));
    assert(!fclose(log));
    assert(!unsetenv("DM_FSLOG") && !unsetenv("DM_FSLOG_HASH"));
    puts("file I/O: 256 positional read/write, size, mode and EOF rounds, 768 verified trace rows");
}

// Mounted media and SDK-only RAM disks. Keep names distinct from the other
// fixtures because permanent host mounts live through the entire process.
extern void *(*t_guest_sym)(const char *);
static int ms_asked, ms_opened, ms_closed, ms_mounted, ms_no_close;
static int ms_sdk_is_mounted(const char *name) {
    assert(FS(IsMounted)("msrom")); // SDK callbacks can re-enter the host.
    ms_asked++;
    return ms_mounted && !strcmp(name, "msram");
}
static void ms_sdk_unmount(const char *name) {
    assert(ms_mounted && !strcmp(name, "msram"));
    ms_mounted = 0;
}
static Result ms_sdk_open(uint64_t *out, const char *p, int mode) {
    if (strcmp(p, "msram:/ok") || mode != 1) return RES_PATH_NOT_FOUND;
    *out = 0x7100000000ull + 16 * ++ms_opened;
    return RES_OK;
}
static void ms_sdk_close(uint64_t h) {
    assert(h > 0x7100000000ull && !(h & 15));
    ms_closed++;
}
static int ms_sdk_mode(uint64_t h) { return (int)(h >> 4) & 3; }
static void *ms_sdk_lookup(const char *s) {
    if (!strcmp(s, "_ZN2nn2fs9IsMountedEPKc")) return (void *)ms_sdk_is_mounted;
    if (!strcmp(s, "_ZN2nn2fs7UnmountEPKc")) return (void *)ms_sdk_unmount;
    if (!strcmp(s, "_ZN2nn2fs8OpenFileEPNS0_10FileHandleEPKci")) return (void *)ms_sdk_open;
    if (!strcmp(s, "_ZN2nn2fs9CloseFileENS0_10FileHandleE") && !ms_no_close) return (void *)ms_sdk_close;
    if (!strcmp(s, "_ZN2nn2fs15GetFileOpenModeENS0_10FileHandleE")) return (void *)ms_sdk_mode;
    return NULL;
}

static void ms_image(const char *file, unsigned n) {
    FILE *f = fopen(file, "wb");
    assert(f);
    uint64_t header[] = {32, 24 + n * 28, n + 1};
    img_ent root = {.a = 1, .b = n};
    fwrite("DMROMFS1", 1, 8, f);
    fwrite(header, 1, sizeof header, f);
    fwrite(&root, 1, sizeof root, f);
    for (unsigned i = 0; i < n; ++i) {
        img_ent child = {.a = 32, .name = i * 4, .nlen = 4, .type = 1};
        fwrite(&child, 1, sizeof child, f);
    }
    for (unsigned i = 0; i < n; ++i) fprintf(f, "%04u", i);
    assert(!fclose(f));
}
static void ms_file(const char *p) {
    FILE *f = fopen(p, "wb");
    assert(f && !fclose(f));
}
static void test_mounts(void) {
    char p[300], name[80], buf[80];
    size_t size, packed, sys;
    uint64_t limit;
    uint8_t limited = 1;
    assert(!mkdir("ms", 0755));
    setenv("DM_ROOT", "ms", 1);
    unsetenv("DM_SYSTEM_DIR");
    assert(dm_system_dir(buf, sizeof buf) == buf && !strcmp(buf, "ms/run/platform/system"));
    assert(dm_system_dir(buf, 4) == buf && !strcmp(buf, "ms/"));
    char long_root[1100], long_dir[1152];
    memset(long_root, 'b', sizeof long_root - 1); long_root[sizeof long_root - 1] = 0;
    setenv("DM_ROOT", long_root, 1);
    assert(dm_system_dir(long_dir, sizeof long_dir) == long_dir);
    assert(!strcmp(long_dir + strlen(long_root), "/run/platform/system"));
    setenv("DM_ROOT", "ms", 1);
    setenv("DM_SYSTEM_DIR", "ms", 1);
    assert(!strcmp(dm_system_dir(buf, 1), "ms"));
    assert(!FS(GetPathLengthMax)(&limit, NULL) && limit == 768);
    assert(!FS(GetEntryNameLengthMax)(&limit, NULL) && limit == 768);
    assert(!FS(GetUtf16PathLengthMax)(&limited, &limit, NULL) && !limited && limit == 768);
    limited = 1;
    assert(!FS(GetUtf16EntryNameLengthMax)(&limited, &limit, NULL) && !limited && limit == 768);
    assert(!FS(QueryRomCache)(&size) && size == 4096);
    assert(!FS(IsPathMounted)(NULL) && !FS(IsMounted)(NULL));
    FS(Unmount)(NULL);
    assert(!mkdir("ms/romfs", 0755) && !mkdir("ms/other", 0755) && !mkdir("ms/extra", 0755));
    assert(!mkdir("ms/romfs_programs", 0755) && !mkdir("ms/sysdata", 0755));
    assert(!mkdir("ms/aoc", 0755) && !mkdir("ms/aoc/8", 0755));
    ms_file("ms/romfs/base");
    ms_file("ms/extra/overlay");
    ms_file("ms/other/sibling");
    ms_file("ms/aoc/9.img");
    ms_file("ms/aoc/8/.dm-case-1");
    assert(!setxattr("ms/aoc/8/.dm-case-1", FS_GUEST_NAME, "ABC", 3, 0, XATTR_NOFOLLOW));
    assert(!symlink("../aoc/8", "ms/sysdata/0000000000000abc"));
    assert(!symlink(".", "ms/aoc/8/link"));
    setenv("DM_AOC_DIR", "ms/aoc", 1);
    setenv("DM_AOC_OVERLAY_8", "ms/extra", 1);
    setenv("DM_ROMFS", "ms/romfs///", 1);
    setenv("DM_ROMFS_OVERLAY", "ms/extra", 1);
    setenv("DM_TEMP", "ms/tmp", 1);
    setenv("DM_SDCARD", "ms/nested/sd///", 1);
    setenv("DM_PROGRAMS", "ms/programs.tsv", 1);
    unsetenv("DM_ROMFS_PROGRAMS");
    ms_image("ms/romfs_programs/1.img", 2);
    assert(!FS(MountRom1)("msrom") && !FS(MountTemp)("mstmp"));
    FS(Unmount)("msrom");
    assert(FS(IsMounted)("msrom") && FS(IsPathMounted)("msrom:/base"));
    assert(FS(IsSdCardInserted)() && FS(MountSdCard)(NULL) == RES_FAIL && FS(MountSdCard)("") == RES_FAIL);
    assert(!FS(QueryAocCache)(&size, 9) && size == 4096);
    assert(!FS(QueryAocCache)(&size, -1) && size == 4096);
    assert(!FS(MountRomIdx)("mscurrent", 0, NULL, 0));
    assert(!FS(MountRomIdx)("msnegative", -1, NULL, 0));
    assert(!FS(QueryAocCache)(&size, 8) && size == 120);
    assert(!FS(QuerySysDataCache)(&size, 1) && size == 4096);
    assert(FS(MountSysData)("msno", 1, NULL, 0) == RES_TARGET_NOT_FOUND);
    assert(!FS(MountSysData)("mssys", 0xabc, NULL, 0));
    assert(!FS(MountAoc)("msdlc", 8, NULL, 0));
    assert(FS(MountAoc)("msno", 99, NULL, 0) == RES_TARGET_NOT_FOUND);
    assert(!FS(MountRomIdx)("msone", 1, NULL, 0));
    int32_t ty;
    assert(!FS(GetEntryType)(&ty, "msone:/0000") && ty == ENT_FILE);
    assert(!FS(GetEntryType)(&ty, "mscurrent:/overlay") && ty == ENT_FILE);
    assert(!FS(GetEntryType)(&ty, "msnegative:/overlay") && ty == ENT_FILE);
    assert(!FS(GetEntryType)(&ty, "msdlc:/overlay") && ty == ENT_FILE);
    FS(Unmount)("msdlc");
    assert(!FS(IsMounted)("msdlc"));

    for (int i = 0; i < 216; ++i) {
        snprintf(p, sizeof p, "ms/aoc/8/%03d%0*d", i, 1 + i % 53, i);
        if (i % 3) ms_file(p);
        else assert(!mkdir(p, 0755));
        ms_image("ms/aoc/7.img", i);
        assert(!FS(QueryRomCacheIdx)(&size, i) && size == 4096);
        assert(!FS(QueryAocCache)(&size, 8) && !FS(QueryAocCache)(&packed, 7));
        assert(!FS(QuerySysDataCache)(&sys, 0xabc) && sys == size);
        printf("media %d %zu %zu\n", i, size, packed);
        snprintf(name, sizeof name, "mssd%d", i);
        assert(!(i % 2 ? FS(MountSdCard)(name) : FS(MountSdCardDebug)(name)));
        assert(FS(IsMounted)(name));
        FS(Unmount)(name);
        assert(!FS(IsMounted)(name));

        // An invalid row, then the first matching row, then a duplicate.
        int idx = i + 32;
        FILE *f = fopen("ms/programs.tsv", "wb");
        assert(f);
        fprintf(f, "%dx\tDM_ROMFS=ms/romfs\n%05d\tX=1\tDM_ROMFS=%s\r\n%d\tDM_ROMFS=ms/other\n",
                idx, idx, i % 2 ? "ms/other" : "", idx);
        assert(!fclose(f));
        const char *mount_name = i % 2 ? "mssib" : "msfallback";
        assert(!FS(MountRomIdx)(mount_name, idx, NULL, 0));
        assert(!FS(GetEntryType)(&ty, i % 2 ? "mssib:/sibling" : "msfallback:/overlay") && ty == ENT_FILE);
    }
    setenv("DM_ROMFS_PROGRAMS", "ms/aoc", 1);
    assert(!FS(MountRomIdx)("msimage", 7, NULL, 0));
    assert(!FS(GetEntryType)(&ty, "msimage:/0214") && ty == ENT_FILE);
    unsetenv("DM_ROMFS_PROGRAMS");
    setenv("DM_SDCARD", long_root, 1);
    assert(FS(MountSdCard)("msbad") == RES_FAIL);
    setenv("DM_SDCARD", "ms/romfs/base", 1);
    assert(FS(MountSdCard)("msbad") == RES_FAIL);
    setenv("DM_SDCARD", "ms/romfs/base/child", 1);
    assert(FS(MountSdCard)("msbad") == RES_FAIL);
    setenv("DM_SDCARD", "", 1);
    assert(FS(MountSdCard)("msbad") == RES_FAIL);

    void *(*previous)(const char *) = t_guest_sym;
    t_guest_sym = ms_sdk_lookup;
    ms_mounted = 1;
    assert(FS(IsMounted)("msrom") && FS(IsPathMounted)("msrom:/x") && ms_asked == 0);
    assert(FS(IsPathMounted)("msram:/x") && !FS(IsPathMounted)("msram") && ms_asked == 1);
    memset(name, 'a', 48);
    strcpy(name + 48, ":/");
    assert(!FS(IsPathMounted)(name) && ms_asked == 1);
    strcpy(name + 47, ":/");
    assert(!FS(IsPathMounted)(name) && ms_asked == 2);
    uint64_t h[256], extra;
    assert(FS(OpenFile)(&extra, "msram:/missing", 1) == RES_PATH_NOT_FOUND);
    for (int i = 0; i < 256; ++i) {
        assert(!FS(OpenFile)(&h[i], "msram:/ok", 1));
        assert(FS(GetFileOpenMode)(h[i]) == ms_sdk_mode(h[i]));
    }
    for (int i = 0; i < 216; ++i) {
        ms_no_close = i & 1;
        assert(FS(OpenFile)(&extra, "msram:/ok", 1) == RES_FAIL && extra == 0);
        ms_no_close = 0;
        int k = (i * 107) % 256;
        FS(CloseFile)(h[k]);
        assert(!FS(OpenFile)(&h[k], "msram:/ok", 1));
        assert(FS(GetFileOpenMode)(h[k]) == ms_sdk_mode(h[k]));
    }
    for (int i = 0; i < 256; ++i) FS(CloseFile)(h[i]);
    assert(ms_closed == ms_opened - 108);
    FS(Unmount)("msrom");
    assert(ms_mounted);
    FS(Unmount)("msram");
    FS(Unmount)("msram");
    assert(!ms_mounted && !FS(IsMounted)("msram"));
    t_guest_sym = previous;
    printf("sdk %d %d %d\n", ms_opened, ms_closed, ms_asked);
    unsetenv("DM_ROOT");
    unsetenv("DM_TEMP");
    unsetenv("DM_SYSTEM_DIR");
    unsetenv("DM_PROGRAMS");
    unsetenv("DM_ROMFS");
    unsetenv("DM_ROMFS_OVERLAY");
    unsetenv("DM_SDCARD");
    unsetenv("DM_AOC_DIR");
    unsetenv("DM_AOC_OVERLAY_8");
}

// Exercise guest-visible records and snapshots in a private test directory.
static void storage_put(const char *path, const void *bytes, size_t length) {
    FILE *file = fopen(path, "wb");
    assert(file && fwrite(bytes, 1, length, file) == length && !fclose(file));
}

static void test_storage(void) {
    const int64_t mib = 1 << 20;
    const uint64_t users[][2] = {{DM_UID0, DM_UID1}, {DM_UID0 + 1, DM_UID1}, {0, 0}};
    const char *records[] = {"storage/save.size", "storage/save_user2.size", "storage/save_device.size"};
    assert(!mkdir("storage", 0755));
    assert(!setenv("DM_TEMP", "storage/tmp", 1));
    assert(!setenv("DM_CONTROL_NACP", "storage/control.nacp", 1));
    assert(!setenv("DM_SAVE", "storage/save///", 1));
    const char registry[] = "nxnative-users-1 03\n";
    storage_put("storage/save.users", registry, sizeof registry - 1);
    assert(!mkdir("storage/tmp_cache01", 0755));
    assert(!mkdir("storage/tmp_cache65536", 0755));
    assert(!mkdir("storage/tmp_cache0x7", 0755));
    assert(!mkdir("storage/tmp_cache65535", 0755));
    assert(!symlink("tmp_cache65535", "storage/tmp_cache1"));
    storage_put("storage/tmp_cache2", "file", 4);
    uint64_t handles[17] = {0};
    for (int i = 0; i < 17; ++i)
        assert(FS(OpenCacheList)(&handles[i]) == (i < 16 ? RES_OK : RES_FAIL));
    for (int i = 0; i < 16; ++i) FS(CloseCacheList)(handles[i]);
    int count = 1;
    assert(FS(ReadCacheList)(&count, NULL, 0, 0) == RES_FAIL && !count);
    int64_t data = -1, journal = -1;
    int index = -1;
    assert(FS(CacheMax)(&index, &data) == 0x7d402 && index == -1 && data == -1);
    assert(FS(SaveSize)(&data, &journal, users[2]) == 0x7d402 && data == -1 && journal == -1);
    assert(FS(SaveSize)(NULL, NULL, NULL) == 0x7d402 && FS(ExtendSave)(NULL, 0, 0) == 0x7d402);
    assert(!FS(SaveExisting)(UINT64_MAX, users[0]) && !FS(SaveExists)(users[2]));
    assert(FS(SaveExisting)(0, users[0]) && FS(SaveExists)(users[0]));
    assert(FS(MountSaveRO)("foreign", UINT64_MAX, users[0]) == 0x7d402);
    assert(FS(MountSave)("baduid", users[2]) == 0x7d402);
    uint8_t flag = 1;
    assert(!FS(RestoreFlag)(&flag, "unused") && !flag);
    assert(!FS(EnsureSave)(users[0]) && !FS(FreeSpace)(&data, "unused") && data == 256 * mib);
    assert(!FS(SaveSizeMax)(&data, &journal) && data == 512 * mib && journal == 256 * mib);

    for (int i = 0; i < 256; ++i) {
        // Missing or partial maxima, zero and negative NACP fields, and
        // independently varying account, device and cache capacities.
        int64_t base = (8 + i % 29) * mib, j = (1 + i % 5) * mib;
        int64_t info[0x3190 / 8] = {0};
        info[0x3080 / 8] = i % 13 ? base : 0;
        info[0x3088 / 8] = i % 23 ? j : -1;
        info[0x3090 / 8] = base + mib;
        info[0x3098 / 8] = 2 * j;
        info[0x3148 / 8] = i % 19 ? base + 6 * mib : 0;
        info[0x3150 / 8] = i % 17 ? j * 4 : 0;
        info[0x3158 / 8] = base + 7 * mib;
        info[0x3160 / 8] = 4 * j;
        info[0x3170 / 8] = i % 7 ? base + i : 0;
        info[0x3178 / 8] = i % 7 ? j - i : 0;
        info[0x3180 / 8] = (base + j) * i;
        info[0x3188 / 8] = 65535 - i * 239;
        const size_t lengths[] = {0x3081, 0x3150, 0x3177, 0x3189, 0x318a};
        storage_put("storage/control.nacp", info, i % 16 < 5 ? lengths[i % 16] : sizeof info);
        int slot = i % 3;
        const char *record = records[slot];
        unlink(record);
        const char *seed[] = {NULL, "1 0", "-3 5", "0 10", "92000000 0\n", "3 99000000 ",
                              "1024000000 100 tail", "40000000+50000000", "?", "1024000000 99999999\n", "3"};
        const char *text = seed[i % (sizeof seed / sizeof *seed)];
        if (text) storage_put(record, text, strlen(text));

        const int64_t sizes[] = {base, -1, base + 1, base + 3*mib, 0, base + 7*mib, base + 9*mib, 1};
        const int64_t journals[] = {j, 4*j, 3*j + 1, -2, 0, 3*j, 5*j};
        int64_t s = sizes[i % 8], t = journals[(i / 8 + i) % 7];
        uint32_t result = slot == 2 ? FS(ExtendDeviceSave)(s, t) : FS(ExtendSave)(users[slot], s, t);
        assert(!(slot == 2 ? FS(DeviceSaveSize)(&data, &journal) : FS(SaveSize)(&data, &journal, users[slot])));
        int64_t max_data, max_journal;
        assert(!FS(SaveSizeMax)(&max_data, &max_journal));
        printf("save %d %x %lld %lld %lld %lld\n", i, result, data, journal, max_data, max_journal);
        if (i % 13 == 0) {
            assert(!FS(SaveSize)(NULL, NULL, users[0]));
            assert(!FS(DeviceSaveSize)(NULL, NULL));
            assert(!FS(SaveSizeMax)(NULL, NULL));
        }

        index = -1;
        data = -1;
        result = FS(CacheMax)(&index, &data);
        printf("max %d %x %d %lld\n", i, result, index, data);
        const int id = 3 + (i * 3193) % 64000;
        assert(!FS(CreateCache)(id, s, t));
        assert(!FS(CreateCache)(id, 999, 999));
        assert(!FS(CacheSize)(&data, &journal, id) && data == s && journal == t);
        char cache_record[80];
        snprintf(cache_record, sizeof cache_record, "storage/tmp_cache%d.size", id);
        if (text) storage_put(cache_record, text, strlen(text));
        else assert(!unlink(cache_record));
        assert(!FS(CacheSize)(&data, &journal, id));
        printf("cache %d %lld %lld\n", i, data, journal);
        uint64_t h;
        assert(!FS(OpenCacheList)(&h) && h);
        assert(!FS(DeleteCache)(id));
        assert(FS(CacheSize)(NULL, NULL, id) == 0x7d402);
        // The list predates the deletion, and a short page must not
        // overwrite the next record. Include an unaligned output buffer.
        uint8_t rows[3 * 32 + 2], expected[sizeof rows];
        int32_t ids[] = {1, id, 65535};
        memset(rows, 0xa5, sizeof rows);
        memset(expected, 0xa5, sizeof expected);
        memset(expected + 1, 0, 3 * 32);
        for (int k = 0; k < 3; ++k) memcpy(expected + 1 + 32*k, ids + k, 4);
        assert(!FS(ReadCacheList)(&count, NULL, h, -1) && !count);
        int first = i % 4;
        assert(!FS(ReadCacheList)(&count, rows + 1, h, first) && count == first);
        assert(rows[1 + first*32] == 0xa5);
        assert(!FS(ReadCacheList)(&count, rows + 1 + first*32, h, 3) && count == 3 - first);
        assert(!memcmp(rows, expected, sizeof rows));
        FS(CloseCacheList)(h);
        FS(CloseCacheList)(h);
        assert(FS(ReadCacheList)(&count, rows, h, 1) == RES_FAIL && !count);
    }
    // Cache mounts create the directory without creating a size record.
    // Releasing the name permits another index on the same name.
    assert(!FS(MountCache0)("cachecheck") && FS(IsMounted)("cachecheck"));
    assert(!access("storage/tmp_cache0", F_OK) && access("storage/tmp_cache0.size", F_OK));
    FS(Unmount)("cachecheck");
    assert(!FS(IsMounted)("cachecheck"));
    assert(!FS(MountCache)("cachecheck", 42) && !access("storage/tmp_cache42", F_OK));
    FS(Unmount)("cachecheck");

    // Read-only saves use the committed directory, even on first launch.
    storage_put("storage/save", "x", 1);
    assert(FS(MountSaveRO)("readcheck", 0, users[0]) == 0x7d402);
    assert(!unlink("storage/save"));
    assert(!FS(MountSaveRO)("readcheck", 0, users[0]));
    assert(FS(IsMounted)("readcheck") && !access("storage/save", F_OK));
    assert(access("storage/save.work", F_OK));
    FS(Unmount)("readcheck");
    assert(!FS(IsMounted)("readcheck"));
    assert(!FS(MountSaveRO)("readcheck", 0, users[1]));
    assert(!access("storage/save_user2", F_OK));
    FS(Unmount)("readcheck");

    // Atomic publish failure must leave the previous directory intact
    // and discard the staging file.
    unlink(records[0]);
    assert(!mkdir(records[0], 0755));
    assert(FS(ExtendSave)(users[0], 36*mib, 0) == RES_FAIL);
    assert(access("storage/save.size.tmp", F_OK) && !rmdir(records[0]));
    unsetenv("DM_SAVE");
    assert(FS(ExtendDeviceSave)(1, 2) == RES_FAIL);
    assert(FS(MountSaveRO)("missing", 0, users[0]) == 0x7d402);
    unsetenv("DM_TEMP");
    unsetenv("DM_CONTROL_NACP");
}

// Keep path mutations and lifecycle checks in a directory with no overlays.
// Both case-sensitive and case-insensitive APFS must present exact guest names.
static void is_file(const char *p) {
    int type = -1;
    assert(!FS(GetEntryType)(&type,p) && type == ENT_FILE);
}
static void absent(const char *p) {
    int type = -1;
    assert(FS(GetEntryType)(&type,p) == RES_PATH_NOT_FOUND && type == -1);
}
static void test_paths(void) {
    setenv("DM_TEMP", "work", 1);
    setenv("DM_ROMFS", "readonly", 1);
    assert(!mkdir("readonly", 0755));
    assert(!FS(MountRom1)("rom") && !FS(MountTemp)("data"));
    assert(FS(CreateDirectory)("rom:/") == RES_PATH_EXISTS);
    assert(FS(CreateFile)("rom:/f",1) == RES_FAIL);
    assert(FS(RenameFile)("data:/f","rom:/f") == RES_RENAME_OTHER_FS);
    assert(FS(CreateFile)("data:/bad-size",-1) == RES_FAIL);
    absent("data:/bad-size");
    absent("data:/../work");
    absent("data:/sub/../../missing");
    absent("data");
    absent("other:/");
    char longpath[1152];
    memset(longpath, 'x', sizeof longpath);
    memcpy(longpath,"data:/",6);
    longpath[sizeof longpath-1]=0;
    assert(FS(CreateDirectory)(longpath) == RES_FAIL);
    assert(!FS(CreateDirectory)("data:/sand"));
    assert(!mkdir("outside", 0700));
    assert(!symlink("../../outside", "work/sand/link"));
    assert(FS(DeleteDirRec)("data:/sand/link") == RES_PATH_NOT_FOUND);
    assert(!FS(CleanDirRec)("data:/sand"));
    assert(!access("outside",F_OK) && access("work/sand/link",F_OK));
    assert(!FS(DeleteDir)("data:/sand"));
    assert(!FS(EnableFileCache)("data:/",NULL,0));
    FS(DisableFileCache)("data:/");
    FS(EnableGlobalCache)(NULL,0);
    FS(DisableGlobalCache)();
    FS(SetPrio)(1);
    assert(!FS(AccessLog)() && !FS(AccessLogMask)(UINT32_MAX));

    for (unsigned i=0; i<256; ++i) {
        char dir[64], file[384], original_name[128], alias[128], renamed[128];
        snprintf(dir,sizeof dir,"data:/p%u",i);
        snprintf(original_name,sizeof original_name,"%s/Item%u",dir,i);
        snprintf(alias,sizeof alias,"%s/item%u",dir,i);
        snprintf(renamed,sizeof renamed,"%s/renamed",dir);
        assert(!FS(CreateDirectory)(dir));
        assert(FS(CreateDirectory)(dir) == RES_PATH_EXISTS);
        assert(FS(DeleteFile)(dir) == RES_PATH_NOT_FOUND);
        const char *sep[]={"/", "\\", "///", "/./", "/abc/../", "\\a/b/../..\\", "/././../x/../"};
        unsigned index=i%7;
        snprintf(file,sizeof file,"%s%sItem%u",dir,sep[index],i);
        uint64_t h=0;
        assert(!FS(CreateFile)(file,i));
        is_file(file);
        if (index==6) {
            absent(original_name);
            assert(!FS(RenameFile)(file,original_name));
        }
        is_file(original_name);
        absent(alias);
        assert(!FS(CreateFile)(alias,2*i+17));
        is_file(alias);
        assert(FS(CreateFile)(alias,0)==RES_PATH_EXISTS);
        assert(FS(RenameFile)(alias,original_name)==RES_PATH_EXISTS);
        assert(!FS(RenameFile)(alias,renamed));
        absent(alias);
        is_file(renamed);
        int64_t size;
        assert(!FS(OpenFile)(&h,renamed,MODE_READ) && !FS(GetFileSize)(&size,h));
        FS(CloseFile)(h);
        assert(size==2*i+17);
        assert(FS(DeleteDir)(dir)==RES_FAIL);
        assert(!FS(DeleteFile)(renamed));
        assert(!FS(RenameDir)(dir,"data:/dst"));
        assert(!FS(CleanDirRec)("data:/dst"));
        assert(!(i%2 ? FS(DeleteDirRec)("data:/dst") : FS(DeleteDir)("data:/dst")));
        printf("path %u %lld\n",i,size);
    }
    // Intentionally leave a file open. Teardown closes the descriptor, drops
    // permanent mount names, and permits another mount using the same name.
    uint64_t h;
    assert(!FS(CreateFile)("data:/leaked", 0));
    // A valid descriptor zero still gets handle 0x10, distinct from null.
    close(STDIN_FILENO);
    assert(!FS(OpenFile)(&h,"data:/leaked",MODE_READ | MODE_WRITE));
    int fd = fh_fd(FH_IN(h));
    assert(fd == 0 && h == 0x10);
    FS(CloseFile)(0);
    assert(fcntl(fd,F_GETFD) >= 0);
    assert(!FS(WriteFile)(h | 7,0,"z",1,NULL));
    char probe;
    assert(!FS(ReadFileExact)(h,0,&probe,1) && probe == 'z');
    dm_fs_teardown();
    assert(fcntl(fd,F_GETFD) < 0 && errno == EBADF);
    assert(!FS(IsMounted)("data") && !FS(IsMounted)("rom"));
    assert(!FS(MountTemp)("data"));
    is_file("data:/leaked");
}

static uint8_t load_one(const char *file) {
    FILE *f = fopen(file,"rb");
    assert(f);
    int byte=fgetc(f);
    assert(byte>=0 && !fclose(f));
    return (uint8_t)byte;
}
static void test_commit(void) {
    const uint64_t uid[2] = {DM_UID0+1,DM_UID1};
    setenv("DM_SAVE","primary",1);
    setenv("DM_TEMP","temp",1);
    setenv("DM_TEST_FS_FAIL","write:2:28",1);
    assert(!mkdir("primary",0755));
    storage_put("primary/\\sub\\old","x",1);
    storage_put("primary/\\..\\bad","x",1);
    storage_put("primary/file","0",1);
    assert(!FS(MountSave)("p",NULL));
    assert(!FS(MountSave)("alias",NULL));
    assert(!FS(MountSave)("second",uid));
    assert(!FS(MountTemp)("tmp"));
    assert(FS(MountSave)("p",NULL)==RES_MOUNT_NAME_EXISTS);
    is_file("p:/sub/old");
    assert(access("bad",F_OK));
    const char *batch[]={"tmp","p","alias"};
    const char *mixed[]={"p","second"};
    const char *bad[]={"p",NULL};
    const char *large[]={"01234567890123456789012345678901"};
    assert(!FS(CommitList)(NULL,0) && !FS(Commit)("missing"));
    assert(FS(CommitList)(NULL,1)==RES_FAIL && FS(CommitList)(batch,-1)==RES_FAIL);
    assert(FS(CommitList)(batch,513)==RES_FAIL && FS(CommitList)(bad,2)==RES_FAIL);
    assert(FS(CommitList)(large,1)==RES_FAIL && FS(CommitList)(mixed,2)==RES_FAIL);
    assert(!dm_fs_commit_count());
    uint64_t h=0;
    assert(!FS(OpenFile)(&h,"alias:/file",MODE_WRITE));
    assert(!FS(WriteFile)(h,0,"1",1,NULL));
    assert(FS(WriteFile)(h,0,"2",1,NULL)==RES_FAIL);
    assert(!FS(CreateFile)("second:/f",4));
    assert(!FS(Commit)("second") && sync_calls[1]==1 && !sync_calls[0]);
    assert(load_one("primary/file")=='0');
    setenv("DM_TEST_FS_FAILAT","reclone",1);
    assert(FS(CommitList)(batch,3)==RES_FAIL && load_one("primary.work/file")=='1');
    assert(FS(Commit)("p")==RES_FAIL && load_one("primary.work/file")=='0');
    assert(g_nfail==2 && g_lasterr==ENOSPC);
    assert(FS(WriteFile)(h,0,"3",1,NULL)==RES_FAIL && FS(SetFileSize)(h,9)==RES_FAIL);
    FS(CloseFile)(h);
    setenv("DM_TEST_FS_FAILAT","guestname,renameback",1);
    assert(FS(RenameFile)("alias:/file","alias:/wrong")==RES_FAIL);
    is_file("p:/wrong");
    assert(FS(Commit)("alias")==RES_FAIL);
    absent("p:/wrong");
    is_file("p:/file");
    assert(g_nfail==3 && g_lasterr==ENOSPC);
    unsetenv("DM_TEST_FS_FAILAT");
    unsigned prev='0';
    for (unsigned i=0; i<208; ++i) {
        uint8_t value=(i*71+7)%256;
        assert(!FS(OpenFile)(&h, i%2 ? "p:/file":"alias:/file", MODE_WRITE));
        assert(!FS(WriteFile)(h,0,&value,1,NULL));
        assert(load_one("primary/file")==prev);
        FS(CloseFile)(h);
        assert(FS(DeleteFile)("p:/missing")==RES_PATH_NOT_FOUND);
        assert(FS(CreateFile)("p:/file",0)==RES_PATH_EXISTS);
        assert(FS(DeleteFile)("alias:/sub")==RES_PATH_NOT_FOUND);
        switch(i%4) {
        case 0: assert(!FS(CommitList)(batch,3)); break;
        case 1: assert(!FS(CommitOpt)("alias",NULL)); break;
        case 2: assert(!FS(CommitSaveData)("p")); break;
        default: assert(!FS(Commit)("alias"));
        }
        assert(load_one("primary/file")==value);
        assert(dm_fs_commit_count()==i+2 && sync_calls[0]==i+1);
        printf("commit %u %u %llu\n",i,value,dm_fs_commit_count());
        prev=value;
    }
    assert(!dm_fs_snapshot_committed("primary","snapshot"));
    assert(load_one("snapshot/file")==prev);
    assert(dm_fs_snapshot_committed("primary","fail")==-1 && errno==ENOSPC && discarded==1);
    assert(!FS(OpenFile)(&h,"alias:/file",MODE_WRITE));
    FS(Unmount)("p");
    assert(!FS(WriteFile)(h,0,"!",1,NULL));
    FS(Unmount)("alias");
    assert(FS(WriteFile)(h,0,"?",1,NULL)==RES_FAIL);
    assert(!FS(MountSave)("p",NULL));
    assert(FS(WriteFile)(h,0,"?",1,NULL)==RES_FAIL);
    FS(CloseFile)(h);
    assert(load_one("primary.work/file")==prev);
    FS(Unmount)("p");
    setenv("DM_TEST_FS_FAILAT","mountclone",1);
    assert(!FS(MountSave)("ro",NULL) && g_nfail==4 && g_lasterr==ENOSPC);
    assert(FS(CreateFile)("ro:/file",0)==RES_PATH_EXISTS);
    assert(FS(CreateFile)("ro:/new",0)==RES_FAIL);
    assert(FS(OpenFile)(&h,"ro:/file",MODE_WRITE)==RES_FAIL);
    assert(!FS(Commit)("ro") && load_one("primary/file")==prev);
}

// Deliberate departure from the C reference on closed or unowned host IDs.
// Calling it on these inputs would let an old ID close another owner's file.
// Run in a dedicated Rust process for each guest width, after the parity tests.
static void stale_file(uint64_t h) {
    int64_t len = -1;
    size_t got = 7;
    char byte = 'x';
    assert(!FS(GetFileOpenMode)(h));
    assert(FS(GetFileSize)(&len, h) == RES_FAIL && len == -1);
    assert(FS(ReadFile)(&got, h, 0, &byte, 1) == RES_FAIL && !got && byte == 'x');
    assert(FS(WriteFile)(h, 0, "!", 1, NULL) == RES_FAIL);
    assert(FS(SetFileSize)(h, 0) == RES_FAIL);
    FS(CloseFile)(h);
    FS(CloseFile)(h | 7);
}

static uint64_t reading, replacement;
static void close_during_prepare(void) {
    before_read = NULL;
    FS(CloseFile)(reading);
    assert(!FS(OpenFile)(&replacement, "safe:/other", MODE_READ));
}
static void test_ownership(void) {
    assert(candidate);
    assert(!mkdir("owned", 0755));
    storage_put("owned/first", "A", 1);
    storage_put("owned/other", "B", 1);
    setenv("DM_TEMP", "owned", 1);
    assert(!FS(MountTemp)("safe"));
    close(STDIN_FILENO);
    uint64_t old;
    assert(!FS(OpenFile)(&old, "safe:/first", MODE_READ | MODE_WRITE));
    assert(old == 0x10);
    FS(CloseFile)(old);
    for (unsigned i = 0; i < 256; ++i) {
        // POSIX assigns the lowest free fd. Reuse it first for an unrelated
        // host file, then for another guest file and then across teardown.
        int locked = open("store.lock", O_CREAT | O_RDWR, 0600);
        assert(locked == 0 && !flock(locked, LOCK_EX | LOCK_NB));
        assert(pwrite(locked, "k", 1, 0) == 1);
        stale_file(old | (i & 15));
        stale_file(FH_OUT(FD_HANDLE(locked)));
        char b;
        assert(pread(locked, &b, 1, 0) == 1 && b == 'k');
        int contender = open("store.lock", O_RDWR);
        assert(contender >= 0 && flock(contender, LOCK_EX | LOCK_NB) < 0 && errno == EWOULDBLOCK);
        assert(!close(contender) && !close(locked));

        uint64_t live;
        int mode = MODE_READ | MODE_WRITE;
        assert(!FS(OpenFile)(&live, "safe:/first", mode));
        assert(live != old && !(live & 15));
        if (g_is_arm32) {
            // Q, H and X marshal 32-bit IDs directly outside the bridge tag.
            assert(live == (uint32_t)live && (live & 0xf0000000) != 0x40000000);
            live = (uint32_t)live;
        } else {
            assert(live > UINT32_MAX && (FH_IN(live) & 0x1ffff) == 1);
            stale_file((uint32_t)live);
        }
        stale_file(old);
        uint8_t expected = (uint8_t)(i * 137 + 13);
        assert(FS(GetFileOpenMode)(live) == mode);
        assert(!FS(WriteFile)(live | (i & 15), 0, &expected, 1, NULL));
        reading = live;
        before_read = close_during_prepare;
        assert(!FS(ReadFileExact)(reading, 0, &b, 1) && (uint8_t)b == expected);
        assert(!before_read && replacement != reading);
        stale_file(reading);
        assert(!FS(ReadFileExact)(replacement, 0, &b, 1) && b == 'B');
        if (i % 8 == 0) {
            dm_fs_teardown();
            assert(!FS(MountTemp)("safe"));
        } else FS(CloseFile)(replacement);
        stale_file(replacement);
        old = live;
    }
}

void fs_compare(int side, int area) {
    candidate=side;
    unsigned long len;
    assert(getsectiondata(DM_HOST_IMAGE, "__DATA", "swforce", &len) && len == 2 * sizeof feo_fs_services);
    for (size_t i = 0; i < sizeof original / sizeof *original; ++i) {
        const hle_force_ent *r = feo_fs_services + i;
        assert(r->fn && !r->to && !strcmp(original[i]->name,r->name) && !strcmp(original[i]->why,r->why));
    }
    assert(!strcmp(dm_save_title(), dm_game_app_title_id()));
    if (area == 7 || area == 8) {
        g_is_arm32 = area == 8;
        test_ownership();
        dm_fs_teardown();
        return;
    }
    void (*test[])(void) = {test_mounts, test_dirs, test_io, test_archive, test_storage, test_paths, test_commit};
    assert(area >= 0 && area < sizeof test / sizeof *test);
    test[area]();
    dm_fs_teardown();
    dm_fs_teardown();
}
