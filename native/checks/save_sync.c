// SPDX-License-Identifier: MIT
// Synthetic Mac-local save_sync.h comparisons. No launcher or cloud provider.
#include "save_sync.h"
#include <assert.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

void dm_save_sync_stop(void);
static const char title[] = "a1b2";
static atomic_int bad_snapshot, stale, slow, late;
static atomic_int hold, paused;

int front_save_sync_fetch(const char *src, const char *dst, ss_cloud_id *id) {
    if (atomic_exchange(&slow, 0)) {
        usleep(80000);
        int r = ss_fetch_copy(src, dst, id);
        late = 1;
        return r;
    }
    return ss_fetch_copy(src, dst, id);
}
int front_save_sync_store(const char *src, const char *dst, const ss_cloud_id *id) {
    if (stale) return SS_STORE_STALE;
    if (hold) {
        paused = 1;
        while (hold) usleep(1000);
    }
    return ss_store_conditional(src, dst, id);
}
void front_save_backup_exclude(const char *dir) {
    assert(!access(dir, F_OK));
}
int dm_fs_snapshot_committed(const char *src, const char *dst) {
    if (bad_snapshot) { errno = EIO; return -1; }
    int r = ss_snapshot_committed_unlocked(src, dst);
    if (r) ss_discard_snapshot(dst);
    return r;
}
static void directory(const char *p) { assert(!mkdir(p, 0755)); }
static void stamp(const char *p, long time) {
    const struct timespec times[2] = {{time, 0}, {time, 0}};
    assert(!utimensat(AT_FDCWD, p, times, 0));
}
static void put(const char *p, const void *s, size_t n, long t) {
    FILE *f = fopen(p, "wb");
    assert(f && fwrite(s, 1, n, f) == n && !fclose(f));
    stamp(p, t);
}
static void file(const char *p, const char *s) { put(p, s, strlen(s), 1010); }
static void expect(const char *p, const char *s) {
    char b[512];
    FILE *f = fopen(p, "rb");
    assert(f && fread(b, 1, sizeof b, f) == strlen(s));
    assert(!memcmp(b, s, strlen(s)) && !fclose(f));
}
static int count_side(const char *side) {
    DIR *d = opendir("save-backups");
    if (!d) { assert(errno == ENOENT); return 0; }
    int n = 0;
    struct dirent *e;
    while ((e = readdir(d))) {
        assert(!strstr(e->d_name, "-stage."));
        if (strstr(e->d_name, side)) n++;
    }
    closedir(d);
    return n;
}
static void stop(void) {
    dm_save_sync_stop();
    save_store_release_all();
    assert(!save_sync_choice_used());
    assert(save_sync_flush(50));
}
static void locks(void) {
    uint64_t a = 0, b = 0;
    assert(!save_store_acquire_temp("owner", &a) && a);
    assert(!save_store_acquire_temp("./owner///", &b) && b == a);
    int fd = open("owner.lock", O_RDWR);
    assert(fd >= 0);
    assert(flock(fd, LOCK_EX | LOCK_NB) && errno == EWOULDBLOCK);
    save_store_release(a);
    assert(flock(fd, LOCK_EX | LOCK_NB) && errno == EWOULDBLOCK);
    assert(!save_store_acquire("owner"));
    save_store_release(b);
    assert(flock(fd, LOCK_EX | LOCK_NB) && errno == EWOULDBLOCK);
    pid_t pid = fork();
    assert(pid >= 0);
    if (!pid) _exit(save_store_acquire("owner") == SS_LOCK_BUSY ? 0 : 1);
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && !WEXITSTATUS(status));
    save_store_release_all();
    assert(!flock(fd, LOCK_EX | LOCK_NB));
    assert(save_sync_mount("owner", title) == SS_LOCK_BUSY);
    close(fd);
    assert(!save_sync_mount("owner", title));
    stop();
    assert(!symlink("owner.lock", "link.lock"));
    assert(save_store_acquire_temp("link", &b) == SS_LOCK_ERR && b == 0);
    assert(save_store_acquire_temp(NULL, &a) == SS_LOCK_ERR && !a);
    assert(save_store_acquire_temp("owner", NULL) == SS_LOCK_ERR);
    assert(save_sync_mount_user("owner", title, 8, 0) == SS_LOCK_ERR);
    save_sync_committed_user(-1);
    save_sync_committed_user(8);
}
static void archive_trial(int i) {
    static unsigned char data[131075], packed[140000];
    for (size_t j = 0; j < sizeof data; j++) data[j] = (i * 79 + j * 13) & 255;
    size_t lengths[] = {0, 1, 2, 63, 32767, 65535, 65536, 65537, 131075};
    size_t len = lengths[i % 9];
    directory("original");
    directory("original/dir");
    file("original/.DS_Store", "skip");
    assert(!symlink("dir", "original/link"));
    put("original/dir/record", data, len, 11000 + i);
    if (i % 2) {
        assert(!setxattr("original/dir/record", "org.d2rmobile.guest-name", data, i + 1, 0, XATTR_NOFOLLOW));
        assert(!setxattr("original/dir", "org.d2rmobile.guest-name", "Dir", 3, 0, XATTR_NOFOLLOW));
    }
    stamp("original/dir", 12000 + i);
    if (i % 3) {
        directory("original_device");
        put("original_device/A", data, i, 9000 + i);
    }
    const char *sizes[] = {" +0050\t -0 ", "100 8\n", "1 -3", "0 0", "2 1 1", "bad",
        "9223372036854775808 1", "1\v23", "1 9223372036854775807\r\n"};
    file("original.size", sizes[i % 9]);
    if (i % 4) file("original_device.size", "111 222");
    ss_meta pre, m, copy;
    assert(!ss_scan("original", &pre));
    assert(!ss_pack("original", title, "packed", &m));
    assert(!strcmp(pre.hash, m.hash) && !strcmp(m.title, "A1B2"));
    assert(!ss_read("packed", "out", &copy) && !strcmp(copy.hash, pre.hash));
    assert(!ss_scan("out/save", &copy) && !strcmp(copy.hash, m.hash));
    assert(m.saved == 11000 + i && m.files == 1 + !!(i % 3));
    assert(ss_read("packed", "out", &copy) == SS_READ_UNAVAILABLE);
    assert(!ss_snapshot_committed_unlocked("original", "snap"));
    assert(!ss_scan("snap", &copy) && !strcmp(copy.hash, m.hash));
    errno = ERANGE;
    ss_discard_snapshot("snap");
    assert(errno == ERANGE && access("snap", F_OK) && access("snap.size", F_OK));
    FILE *f = fopen("packed", "rb");
    assert(f);
    size_t n = fread(packed, 1, sizeof packed, f);
    assert(n && n < sizeof packed && !fclose(f));
    unsigned checksum = 0;
    for (size_t k = 0; k < n; k++) checksum = checksum * 31 + packed[k];
    printf("packed %d %zu %08x %s %d %lld\n", i, n, checksum, m.hash, m.files, m.bytes);
    switch (i % 7) {
        case 0: packed[8] = 2; break;
        case 1: n = (size_t)(i * 73) % n; break;
        case 2: packed[n++] = 1; break;
        case 3: packed[144] = 4; break;
        case 4: packed[16] ^= 1; break;
        case 5: memcpy(packed + 168, "save/../", 8); break;
        case 6: packed[148] = 255; packed[149] = 255; break;
    }
    put("invalid", packed, n, 100);
    int r = ss_read("invalid", NULL, &copy);
    assert(r == (i % 7 ? SS_READ_MALFORMED : SS_READ_UNAVAILABLE));
    assert(!copy.files && !copy.hash[0] && !copy.bytes);
    assert(ss_read("absent", NULL, &copy) == SS_READ_UNAVAILABLE && errno == ENOENT);
    const char *h[] = {"", "A", "B", "C"};
    for (int ask = 0; ask < 2; ask++) {
        int both = 0;
        int way = ss_decide(h[i % 4], h[(i >> 2) % 4], h[(i >> 4) % 4],
                            i % 3, (i >> 2) % 3, ask, &both);
        printf("decision %d %d\n", way, both);
    }
}
static void lifecycle(int i) {
    int user = (i / 14) % 8, mode = i % 14;
    char cloud[128] = "cloud%root/A1B2/save.dmsync";
    if (user) snprintf(cloud, sizeof cloud, "cloud%%root/A1B2/save_user%d.dmsync", user + 1);
    directory("cloud%root"); directory("cloud%root/A1B2");
    directory("save"); directory("remote");
    if (mode != 1) {
        put("save/data", "mine", 4, 4000 + i);
        file("save.size", "230 4\n");
    }
    directory("save_device");
    if (mode != 1 || user) file("save_device/d", "device");
    put("remote/data", "theirs", 6, 5000 + i);
    file("remote.size", "140 6\n");
    ss_meta remote, after;
    if (mode == 11 && user) assert(!unlink("save_device/d"));
    assert(!ss_pack(mode == 11 ? "save" : "remote", mode == 8 ? "abcd" : title, cloud, &remote));
    if (mode == 11 && user) file("save_device/d","device");
    if (mode == 0 || mode == 13) assert(!unlink(cloud));
    if (mode == 6 || mode == 12) file(cloud, "damaged");
    if (mode == 7) {
        FILE *f = fopen(cloud, "r+b");
        assert(f && !fseek(f, 8, SEEK_SET) && fputc(2, f) == 2 && !fclose(f));
    }
    setenv("DM_SAVE_SYNC", i % 2 ? "cloud%root///" : "cloud%root/A1B2", 1);
    char choice[128] = "ask";
    if (mode == 2 || mode == 3 || mode == 10)
        snprintf(choice, sizeof choice, "%s:%s", mode == 2 ? "cloud" : "local", remote.hash);
    if (mode == 5) strcpy(choice, "offline");
    if (mode == 9) strcpy(choice, "local:00000000000000000000000000000000");
    setenv("DM_SAVE_SYNC_CHOICE", choice, 1);
    char report[1024], short_out[8];
    assert(!save_sync_report_user("save///", title, NULL, user, 5000, report, sizeof report));
    assert(save_sync_report_user("save", title, "", user, 5000, short_out, sizeof short_out) == -1);
    assert(!strcmp(short_out, "sync=0 "));
    printf("before %d %s\n", i, report);
    stale = mode == 12;
    bad_snapshot = mode == 13;
    assert(!save_sync_mount_user("save", title, user, mode != 10));
    assert(!save_sync_mount_user("save", title, user, mode != 10));
    int flushed = save_sync_flush(5000);
    int success = mode == 0 || mode == 1 || mode == 2 || mode == 3 || mode == 6 || mode == 10 || mode == 11;
    assert(flushed == success);
    assert(save_sync_choice_used() == (mode == 2 || mode == 3 || mode == 9));
    assert(!save_sync_report_user("save", title, "cloud%root", user, 5000, report, sizeof report));
    printf("after %d %s %d %d %d\n", i, report, count_side(" local"), count_side(" cloud"), count_side(" start"));
    if (user) expect("save_device/d", "device");
    if (mode == 1 || mode == 2 || mode == 10) {
        expect("save/data", "theirs");
        expect("save.size", "140 6\n");
    }
    if (success) {
        assert(!ss_read(cloud, NULL, &after));
        assert(strstr(report, after.hash));
        put("save/data", &i, sizeof i, 6000 + i);
        save_sync_committed_user(user);
        assert(save_sync_flush(5000));
        assert(!ss_read(cloud, NULL, &after) && after.saved == 6000 + i);
        printf("commit %d %s %d\n", i, after.hash, after.files);
    }
    stop();
    assert(save_sync_after_exit_user("save///", title, user) == success);
    if (mode == 12) expect(cloud, "damaged");
    bad_snapshot = stale = 0;
}
// The original C parser accepts duplicate rows. Check the Rust rejection
// path separately while keeping the valid recovery comparisons shared.
static void malformed_journals(const char *folder, const char *size) {
    const char *rows[] = {"kept\tsave-backups/old\n", folder, "folder\t1\t1\t0\t0\n", size, "size\t1\t0\t0\t0\n"};
    const struct { int replace; const char *line; } bad[] = {
        {-1, "kept\t\n"}, {-1, "folder\t0\t0\t0\t0\n"}, {-1, rows[2]},
        {-1, "size\t0\t0\t0\t0\n"}, {-1, rows[4]}, {-1, "unknown\t0\n"},
        {1, "folder\t0\t2\t1\n"}, {2, "folder\t1\t1\t0\t0\textra\n"},
        {2, "folder\t1\t0\t17\t21\n"}, {2, "folder\t1\t1\t17\t21\n"},
        {3, "size\t0\t0\t17\t21\n"}, {4, "size\t1\t0\t0\t0\textra\n"},
        {4, "size\t1\t2\t1\t1\n"}, {4, ""}
    };
    for (int user = 0; user < 8; user++) {
        for (int reverse = 0; reverse < 2; reverse++) {
            for (size_t i = 0; i < sizeof bad / sizeof *bad; i++) {
                char journal[512] = "";
                for (int j = 0; j < 6; j++) {
                    int k = reverse ? 4 - j : j - 1;
                    const char *line = k == bad[i].replace ? bad[i].line : (k >= 0 ? rows[k] : "");
                    assert(strlcat(journal, line, sizeof journal) < sizeof journal);
                }
                file("save.pull", journal);
                assert(save_sync_mount_user("save", title, user, 0) == -1);
                expect("save.pull", journal);
                expect("save/record", "incoming");
                expect("save.size", "123 4\n");
                expect("save_device/imported", "second");
                expect("save_device.size", "900 200");
                expect("save-backups/old/save/record", "prior");
                expect("save-backups/old/save.size", "234 4\n");
                stop();
            }
        }
    }
}
static void recovery(int rust) {
    directory("recovery");
    assert(!chdir("recovery"));
    setenv("DM_SAVE_SYNC", "0", 1);
    directory("save-backups");
    directory("save-backups/old");
    directory("save-backups/old/save");
    file("save-backups/old/save/record", "prior");
    file("save-backups/old/save.size", "234 4\n");
    directory("save");
    file("save/record", "incoming");
    file("save.size", "123 4\n");
    directory("save_device");
    file("save_device/imported", "second");
    file("save_device.size", "900 200");
    struct stat d, cap;
    assert(!stat("save-backups/old/save", &d) && !stat("save-backups/old/save.size", &cap));
    char journal[512], folder[80], size[80];
    snprintf(folder, sizeof folder, "folder\t0\t2\t%llu\t%llu\n", (unsigned long long)d.st_dev, d.st_ino);
    snprintf(size, sizeof size, "size\t0\t1\t%llu\t%llu\n", (unsigned long long)cap.st_dev, cap.st_ino);
    if (rust) malformed_journals(folder, size);
    snprintf(journal, sizeof journal, "kept\tsave-backups/old\n%sfolder\t1\t1\t0\t0\n%ssize\t1\t0\t0\t0\n", folder, size);
    file("save.pull", journal);
    char report[1024];
    assert(!save_sync_report("save", title, NULL, 1, report, sizeof report) && strstr(report, "pull=1"));
    assert(!save_sync_after_exit("save", title));
    assert(!save_sync_mount("save", title));
    expect("save/record", "prior");
    expect("save.size", "234 4\n");
    assert(access("save.pull", F_OK) && access("save_device.size", F_OK));
    assert(!access("save_device", F_OK) && access("save_device/imported", F_OK));
    stop();
    // A legacy journal omits both size rows. Leave capacity records alone.
    snprintf(journal, sizeof journal, "# legacy\nkept\t\n%sfolder\t1\t1\t0\t0\n", folder);
    file("save.pull", journal);
    assert(!save_sync_mount("save", title) && access("save.pull", F_OK));
    expect("save/record", "prior");
    expect("save.size", "234 4\n");
    stop();
    file("save.pull", "kept\tmissing\nfolder\t0\t2\t1\t1\nfolder\t1\t1\t0\t0\n");
    assert(save_sync_mount("save", title) == -1);
    assert(!unlink("save.pull"));
    assert(save_sync_mount("save", title) == -1);
    stop();
    file("save.pull", "interrupted");
    assert(save_sync_mount("save", title) == -1);
    stop();
    assert(!unlink("save.pull"));
    directory("save-backups/.start-stage.dead");
    directory("save-backups/retain this");
    for (int i = 0; i < 14; i++) {
        put("save/record", &i, sizeof i, 15000);
        assert(!save_sync_mount("save", title));
        stop();
    }
    assert(!save_sync_mount("save", title));
    stop();
    assert(count_side(" start") == 10 && !access("save-backups/retain this", F_OK));
    assert(!chdir(".."));
}
static void *replace(void *v) {
    ss_cloud_id missing = {0};
    return (void *)(intptr_t)ss_store_conditional(v, "dest", &missing);
}
static void simultaneous(void) {
    file("left", "left"); file("right", "right");
    pthread_t th;
    assert(!pthread_create(&th, NULL, replace, "left"));
    int right = (int)(intptr_t)replace("right");
    void *r;
    assert(!pthread_join(th, &r));
    assert((int)(intptr_t)r == 1 - right);
    expect("dest", right ? "right" : "left");
    ss_cloud_id id;
    assert(ss_fetch_copy("dest", "copy", &id) == 1);
    assert(!rename("left", "dest"));
    assert(ss_store_conditional("right", "dest", &id) == 0);
    expect("dest", "left");
    file(".missing.icloud", "pending");
    assert(ss_fetch_copy("missing", "copy", &id) == -1 && errno == EAGAIN && !id.present);
    assert(ss_store_conditional("right", "missing", &id) == 0);
    assert(access("missing", F_OK));
}
static void pending_upload(void) {
    directory("pending");
    assert(!chdir("pending"));
    directory("save");
    file("save/a", "one");
    setenv("DM_SAVE_SYNC", "sync", 1);
    setenv("DM_SAVE_SYNC_CHOICE", "ask", 1);
    hold = 1;
    assert(!save_sync_mount("save", title));
    while (!paused) usleep(1000);
    file("save/a", "second");
    save_sync_committed();
    assert(!save_sync_flush(1));
    hold = 0;
    assert(save_sync_flush(5000));
    stop();
    char report[1024];
    slow = 1;
    assert(!save_sync_report("save", title, NULL, 1, report, sizeof report) && strstr(report, "cloud=-1"));
    assert(!save_sync_report("save", title, NULL, 1000, report, sizeof report) && strstr(report, "cloud=1"));
    while (!late) usleep(1000);
    ss_meta local, cloud;
    assert(!ss_scan("save", &local) && !ss_read("sync/A1B2/save.dmsync", NULL, &cloud));
    assert(!strcmp(local.hash, cloud.hash) && local.bytes == 6);
    assert(!chdir(".."));
}
void exercise(const char *root, int rust) {
    alarm(180);
    assert(!chdir(root));
    locks();
    simultaneous();
    recovery(rust);
    pending_upload();
    for (int i = 0; i < 224; i++) {
        char dir[32];
        snprintf(dir, sizeof dir, "trial-%d", i);
        directory(dir);
        assert(!chdir(dir));
        archive_trial(i);
        lifecycle(i);
        assert(!chdir(".."));
    }
}
