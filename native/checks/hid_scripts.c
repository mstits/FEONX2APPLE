// SPDX-License-Identifier: MIT
// Included by hid.c. All input, control commands and frame ticks are synthetic.
// Asynchronous tests wait for observable events before advancing the frame.
#include <stdatomic.h>
#include <unistd.h>

void hid_keys_init(void);
void dm_rec_finish(void);
void (*_Atomic dm_touch_observer)(const dm_touch *, int);
static _Atomic uint64_t script_frame;
static _Atomic int script_mark, touch_events, touch_clock;
static _Thread_local bool touch_worker;

uint64_t dm_guest_frame(void) {
    uint64_t f = atomic_load(&script_frame);
    if (touch_worker) atomic_store(&touch_clock, atomic_load(&touch_events));
    return f;
}

static void script_number(uint64_t n) { emit(&n, sizeof n); }
static void script_text(const char *s) { emit(s, strlen(s) + 1); }

void dm_touch_script(const dm_touch *points, int n) {
    assert(n == 0 || (n == 1 && points));
    script_number(n);
    if (n) emit(points, sizeof *points);
    touch_worker = true;
    atomic_fetch_add(&touch_events, 1);
}

int dm_amiibo_scan(const char *path) { script_text(path); return 1; }
void dm_amiibo_remove(void) { script_text("removed"); }
void crash_dump_now(const char *why) { script_text(why); }
void probe_atrace(uint64_t a, uint64_t n) { script_number(a); script_number(n); }
void dm_oe_execute(int i, const void *params, size_t n) {
    assert(!params && !n);
    script_number(i);
}
void front_web_shot(const char *path) { script_text(path); }
void dm_gfx_shot_at(long k, const char *path) { script_number(k); script_text(path); }
void dm_gfx_texlist(int target) { script_number(target); }
void dm_gfx_restop(void) { script_text("restop"); }
void dm_gfx_memtrim(void) { script_text("memtrim"); }
void dm_gfx_addr_note(uint64_t a, char *note, size_t n) {
    script_number(a);
    snprintf(note, n, " synthetic");
}
void dm_gfx_texraw(uint64_t serial, const char *path) {
    script_number(serial);
    script_text(path);
}
void dm_gfx_bufsnap(const char *key, uint64_t a, size_t n, const char *path) {
    script_text(key);
    script_number(a);
    script_number(n);
    script_text(path);
}
void dm_ctl_peek(uint64_t a, int count) { script_number(a); script_number(count); }
void dm_ctl_memdump(uint64_t a, uint64_t n, const char *path) {
    script_number(a);
    script_number(n);
    script_text(path);
}
void dm_ctl_cvar_i32(uint64_t off, int32_t v) { script_number(off); script_number(v); }
void dm_ctl_cvar_f32(uint64_t off, float v) { script_number(off); emit(&v, sizeof v); }
void mtl_hdr_set_requested(int m) { script_number(m); }
void dm_gfx_texdump_next(const char *path) { script_text(path); }
void dm_gfx_passdump_next(long n) {
    script_number(n);
    atomic_store(&script_mark, (int)n);
}

static void expect_marker(int value) {
    for (int i = 0; i < 5000 && atomic_load(&script_mark) != value; ++i)
        usleep(1000);
    assert(atomic_load(&script_mark) == value);
}

static void check_commands(void) {
    FILE *file = fopen("control", "w");
    assert(file);
    fputs("# ignored\r\n\namiibo synthetic.bin\namiibo-remove\ndump\n"
          "atrace def123 0x10\nprogram 3\nwebshot synthetic page\nshot synthetic image\n"
          "texlist 2\nrestop\nmemtrim\naddr 11223344\ntexraw 99442   synthetic texture\n"
          "bufsnap test 123abc 0x300 output\nbufsnap invalid\n"
          "peek abcdef 19\nmemdump 110a 0100   synthetic data\ncvari 555 -1\ncvarf 111 0.25\n"
          "env DM_HDR=2\nenv DM_HDR=x\nenv DM_SYNTHETIC_HID=sentinel\n"
          "texdump synthetic-%d\ndrag invalid\ndrag 0.25 0.5 1 0 0\n"
          "P8 A+ZL~0\nB+T0.25x0.125~0\r\npassdump 101\nP3 L+X", file);
    assert(!fclose(file));
    assert(!setenv("DM_CTL", "control", 1));
    hid_keys_init();
    expect_marker(101);
    assert(getenv("DM_SYNTHETIC_HID") && !strcmp(getenv("DM_SYNTHETIC_HID"), "sentinel"));
    file = fopen("control", "a");
    assert(file);
    fputs("+Y~0\n", file);
    for (int i = 0; i < 256; ++i)
        fprintf(file, "texraw %d synthetic-%d\ncvari %x %d\n", i * 73, i, 73 + i, 17 - i);
    fputs("passdump 202\n", file);
    assert(!fclose(file));
    expect_marker(202);
    for (uint32_t id = 0; id < DM_PLAYERS; ++id) {
        NpadState state;
        h_hid_StateFullKey(&state, &id);
        emit(&state, sizeof state);
    }
    assert(dm_players_reported() == 3);
}

static void expect_press(uint64_t buttons, int touches) {
    for (int i = 0; i < 5000; ++i) {
        if (dm_cheats_keys() == buttons && atomic_load(&touch_events) == touches &&
            atomic_load(&touch_clock) == touches)
            return;
        usleep(1000);
    }
    assert(0 && "timed script did not publish its state");
}

static void check_timed(void) {
    char steps[8192] = "f0:A+T0.1x0.2~f1,p2:f0:ZR~f3,f1:B+T0.3x0.4~f1,"
                       "f2:X~f1,0:Y+T0.15x0.6~0,f3:A+T0.1x0.6~f2";
    size_t len = strlen(steps);
    for (int i = 0; i < 200; ++i) {
        int n = snprintf(steps + len, sizeof steps - len, ",f%d:%c+T0.%03dx0.%03d~f1",
                         i + 6, "ABXY"[i % 4], 2 * i, 800 - i);
        assert(n > 0 && (size_t)n < sizeof steps - len);
        len += n;
    }
    assert(!setenv("DM_KEYS", steps, 1));
    hid_keys_init();
    expect_press(DM_BTN_A | DM_BTN_ZR, 1);
    atomic_store(&script_frame, 1);
    expect_press(DM_BTN_B | DM_BTN_ZR, 2);
    atomic_store(&script_frame, 2);
    expect_press(DM_BTN_X | DM_BTN_ZR, 3);
    atomic_store(&script_frame, 3);
    // Wait for the release clock read too. The next frame step is already
    // due, but the two presses must be separated by a presented frame.
    expect_press(0, 5);
    atomic_store(&script_frame, 4);
    expect_press(DM_BTN_A, 6);
    atomic_store(&script_frame, 5);
    expect_press(0, 7);
    for (int i = 0; i < 200; ++i) {
        atomic_store(&script_frame, i + 6);
        expect_press(1ull << (i % 4), i + 8);
    }
    atomic_store(&script_frame, 206);
    expect_press(0, 208);
    uint64_t buttons;
    int32_t axes[4];
    dm_input_peek(&buttons, axes);
    script_number(buttons);
    assert(buttons == (DM_BTN_A | DM_BTN_B | DM_BTN_X | DM_BTN_Y | DM_BTN_ZR));
}

static void check_frames(void) {
    FILE *file = fopen("steps", "w");
    assert(file);
    fputs("invalid,p0:f0:A~f0,p9:f0:ZL~f1,f1:BadKey~f0,"
          "f0:A+LS+RS+L+R+ZL+ZR+Plus+Minus+Left+Up+Right+Down+SL+SR+Shake~f0,"
          "p5:F2:rleft+lUp~F2*64/4,p7:f5:L-1/1+R0.25/-0.5~f0*77/3\n", file);
    static const char *const keys[] = {
        "A", "b+Y", "X+Left", "LLeft+LDown", "RRight+RUp", "L0.50/-0.50",
        "L0.13/1+R-1/0+Plus", "RDown+RLeft", "LRight+LUp", "L1.1/0+ZR",
        "T0.25x0.50+LS", "t0.35x0.15", "R-0.1/0.8+L+SL", "A+Minus+SR"
    };
    for (int i = 255; i >= 0; --i) {
        int p = (i % 8) + 1;
        fprintf(file, "%c%d:f%d:%s~f%d%s", (i & 1) ? 'P' : 'p', p, i,
                keys[(i * 5) % (sizeof keys / sizeof *keys)], (i * 3) % 11,
                i % 3 == 0 ? "\r\n" : i % 3 == 1 ? ", " : "\t");
    }
    fputs("f96:T0.0x0.4~f2,f98:T0.9x0.9~f2,f100:B~f2", file);
    assert(!fclose(file));
    assert(!setenv("DM_KEYS", "@steps", 1));
    assert(!setenv("DM_REC", "recording", 1));
    hid_keys_init();
    assert(dm_players_reported() == DM_PLAYERS);
    void (*observe)(const dm_touch *, int) = atomic_load(&dm_touch_observer);
    assert(observe);
    for (int i = 0; i < 272; ++i) {
        atomic_store(&script_frame, i);
        dm_touch points[2] = {{0, (i % 17) * 0.003f, (i % 11) * 0.01f}, {1, 0.9f, 0.8f}};
        if (i % 6) observe(points, 2);
        if (!(i % 3)) observe(NULL, 0);
        for (uint32_t id = 0; id < DM_PLAYERS; ++id) {
            int seed = 97 * i + (int)id * 117;
            uint64_t buttons = (1ull << (seed % 16)) | ((seed % 3) ? DM_BTN_RSL : DM_BTN_RSR);
            if (seed % 13 == 0) buttons |= DM_BTN_SHAKE;
            for (int read = 0; read < 2; ++read) {
                if (i % 7 == 2 || read)
                    dm_pad_set_player(id, 0, 0, 0, 0, 0);
                else
                    dm_pad_set_player(id, buttons, -32768, 0, 32767, 0);
                if (read && seed % 4)
                    dm_pad_set_player(id, 0, seed, -seed, -32768, seed % 7);
                NpadState state;
                h_hid_StateFullKey(&state, &id);
                emit(&state, sizeof state);
            }
        }
        if (i == 87) dm_rec_finish();
    }
    dm_rec_finish();
    dm_rec_finish();
    file = fopen("recording", "rb");
    assert(file);
    char block[2048];
    size_t n, total = 0;
    while ((n = fread(block, 1, sizeof block, file))) {
        emit(block, n);
        total += n;
    }
    assert(total > 4096 && feof(file) && !fclose(file));
}

static void check_scripts(const char *arg) {
    if (!strcmp(arg, "scripts")) check_frames();
    else if (!strcmp(arg, "ctl")) check_commands();
    else if (!strcmp(arg, "timed")) check_timed();
    else abort();
}
