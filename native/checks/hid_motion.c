// SPDX-License-Identifier: MIT
// Included by hid.c in both test binaries. The C fusion header provides a
// numerical oracle for long rotations, independent of the selected driver.
#include "motion_fusion.h"

static int motion_clock_pinned;
static uint64_t motion_lag_ns;
int guest_clock_pinned(void) { return motion_clock_pinned; }
uint64_t guest_ns_at_host_time(uint64_t t) {
    return motion_clock_pinned ? now : (t > motion_lag_ns ? t - motion_lag_ns : 0);
}

static void motion_read(uint32_t handle, int n) {
    SixAxisState s[24], current;
    NpadImuSample imu[24], replay[24];
    assert(n >= 1 && n <= 24);
    memset(s, 0xa5, sizeof s);
    memset(imu, 0x6b, sizeof imu);
    int k = h_hid_SixStates(s, n, &handle);
    int m = h_hid_ImuSamples(imu, n, handle);
    int summary[] = {k, m, (int)h_hid_SixRest(&handle)};
    assert((!k || k == n) && m >= 0 && m <= n && m <= 16);
    for (int i = 0; i < k; ++i) {
        assert(s[i].attributes == 1 && s[i].delta_ns == 5000000);
        assert(s[i].sampling == s[0].sampling - i);
    }
    for (int i = 0; i < m; ++i) {
        assert(imu[i].delta_ns == 5000000 && imu[i].sampling == imu[0].sampling + i);
        assert(imu[i].sampling > 0);
    }
    h_hid_SixState(&current, &handle);
    assert(!memcmp(&current, s, sizeof current));
    assert(h_hid_ImuSamples(replay, n, handle) == m);
    assert(!memcmp(replay, imu, sizeof *imu * m));
    emit(summary, sizeof summary);
    emit(s, sizeof s);
    emit(imu, sizeof imu);
}

static void motion_calibration(void) {
    uint32_t h = 3, alias = 0x20003, right = 0x10003;
    uint8_t cal[0x744], check[0x744];
    float ic[50];
    assert(h_hid_SixIcInfo(ic, &h) == 0 && ic[0] == 2000.f && ic[25] == 8.f);
    emit(ic, sizeof ic);
    assert(!h_hid_SixCalLoad(check, &h));
    emit(check, sizeof check);
    for (int i = 0; i < 208; ++i) {
        for (size_t j = 0; j < sizeof cal; ++j) cal[j] = (uint8_t)(i * 13 + j);
        assert(!h_hid_SixCalStore(&alias, cal));
        assert(!h_hid_SixCalLoad(check, &h) && !memcmp(cal, check, sizeof cal));
        assert(!h_hid_SixCalLoad(check, &right));
        for (size_t j = 0; j < sizeof check; ++j) assert(!check[j]);
        assert(!h_hid_SixPassOn(&h, i));
        assert(h_hid_SixPassQ(&alias) == (i & 1) && !h_hid_SixPassQ(&right));
        uint32_t bad = i & 1 ? 0x80803 : 0x30003;
        uint32_t code = i & 1 ? 0x58aca : 0xd6ca;
        assert(h_hid_SixIcInfo(ic, &bad) == code);
        assert(h_hid_SixCalLoad(check, &bad) == code);
        assert(h_hid_SixCalStore(&bad, cal) == code);
        assert(h_hid_SixPassOn(&bad, 1) == code && !h_hid_SixPassQ(&bad));
    }
    dm_hid_touch_teardown();
    assert(!h_hid_SixPassQ(&alias));
}

static void motion_fusion_trials(void) {
    const uint32_t h = 3;
    const motion_map identity = {{0,1,2}, {1,1,1}, 1, 1};
    motion_state oracle;
    motion_reset(&oracle);
    dm_motion_clear(0);
    dm_motion_clear_hid(0);
    now = (now / 5000000 + 100) * 5000000;
    for (int i = 0; i < 480; ++i) {
        float a[] = {0.003f * (i % 29 - 14), 0.01f * (i % 11 - 5), -1};
        float r[] = {0.2f * (i % 13 - 6), -0.02f * (i % 43), 0.5f};
        if (i == 170) r[2] = NAN;
        if (i == 260) a[1] = INFINITY;
        now += 5000000;
        dm_motion_set_hid(0, a, r, now);
        motion_update(&oracle, &identity, a, r, i ? 0.005f : 0, 0.5f);
        SixAxisState s;
        h_hid_SixState(&s, &h);
        assert(s.sampling == now / 5000000 && s.attributes);
        for (int j = 0; j < 3; ++j) {
            assert(s.acc[j] == oracle.acc[j] && s.gyro[j] == oracle.gyro[j]);
            assert(fabsf(s.angle[j] - oracle.angle[j]) < 0.00001f);
            for (int k = 0; k < 3; ++k)
                assert(fabsf(s.dir[j * 3 + k] - oracle.R[k][j]) < 0.00001f);
        }
    }
    dm_motion_clear_hid(0);
    uint8_t cal[0x744];
    const float flat[] = {0,0,-1}, bias[] = {0.01f, -0.004f, 0.002f};
    now = (now / 1000000000 + 1) * 1000000000 - 10000000;
    for (int i = 0; i < 321; ++i) {
        now += 10000000;
        dm_motion_set(0, flat, bias);
        assert(h_hid_SixCalLoad(cal, &h) == (i < 201 ? 0xd8ca : 0));
    }
    SixAxisState s;
    h_hid_SixState(&s, &h);
    assert(fabsf(s.gyro[0]) < 0.00001f);
    dm_motion_clear(0);

    // Sustained HID movement must win over a stuck GC report, then cede
    // control as soon as that controller reports a substantial movement.
    const float spin[] = {0.8f,0,0}, zero[] = {0,0,0};
    for (int i = 0; i < 30; ++i) {
        now += 10000000;
        dm_motion_set(0, flat, zero);
        dm_motion_set_hid(0, flat, spin, now);
        assert(h_hid_SixRest(&h) == (i < 21));
    }
    now += 10000000;
    dm_motion_set(0, flat, (float[]){0,0.4f,0});
    h_hid_SixState(&s, &h);
    assert(s.gyro[1] > 0.05f && !s.gyro[0]);
    dm_motion_clear(0);
    dm_motion_clear_hid(0);
}

static void check_motion(void) {
    uint32_t h = 3, id = 0, console = 0;
    SixAxisState current;
    const float zero[] = {0,0,0}, flat[] = {0,0,-1};
    h_hid_InitNpad();
    h_hid_SetStyles(31);
    int mode_value = 2;
    h_hid_SixStart(&h);
    h_hid_GyroSet(&h, &mode_value);
    assert(h_hid_GyroGet(&h) == 1 && !h_hid_SixFw(&h));
    h_hid_SixFusionOn(&h, 1);
    assert(!h_hid_SixFusionQ(&h));
    float a = 5, b = 2;
    h_hid_FusionSet(&h, a, b);
    h_hid_FusionGet(&a, &b, &h);
    assert(!a && !b);
    h_hid_FusionReset(&h);
    h_hid_SixNewlyReset(&h);
    assert(!h_hid_SixNewly(&h));
    h_hid_ConsoleSensorInit();
    h_hid_ConsoleSensorHandle(&console);
    assert(console == 0x13);
    h_hid_ConsoleSensorStart(&console);
    h_hid_ConsoleSensorStop(&console);
    assert(!h_hid_SevenInit(NULL, 0) && !h_hid_SevenStart());
    h_hid_SevenReset();
    assert(h_hid_SevenRest() && !h_hid_SevenStates(NULL, 3));
    assert(!h_hid_SevenStop() && !h_hid_SevenFini());
    assert(!h_hid_ImuIs() && !h_hid_ImuSamples(&current, 1, h));
    assert(!h_hid_ImuEnable(NULL, 0) && h_hid_ImuIs());
    assert(h_hid_ImuEnable(&current, sizeof current) == 0x2908ca);
    assert(!h_hid_ImuSamples(NULL, 16, h) && !h_hid_SixStates(NULL, 16, &h));
    assert(!h_hid_SixStates(&current, -1, &h) && h_hid_SixRest(NULL));
    for (int i = 0; i < 256; ++i) {
        uint32_t handles[2] = {99, 99};
        uint32_t mask = ((i & 7) << 12) | (i >> 2);
        int count = h_hid_SixHandles(handles, i % 5 - 1, &id, mask);
        emit(&count, sizeof count);
        emit(handles, sizeof handles);
    }
    now = 0;
    motion_read(h, 20);
    for (int i = 0; i < 220; ++i) {
        now += (i % 23 + 1) * 1500000;
        motion_read(i % 17 ? h : 0x01000003, 1 + i % 24);
    }
    now -= 50000000;
    motion_read(h, 8);
    now = 100000000;
    motion_read(h, 20);
    dm_motion_set(-1, flat, zero);
    dm_motion_set_switch(1, flat, zero);
    dm_motion_set_hid(0, flat, zero, now + 1);
    dm_motion_set_hid(0, flat, zero, 0);
    dm_motion_set_joy(8, 0, flat, zero, now);
    dm_motion_set(0, zero, zero);
    motion_read(h, 3);
    dm_input_set(DM_BTN_SHAKE, 0, 0, 0, 0);
    now += 62000000;
    motion_read(h, 16);
    dm_input_set(0, 0, 0, 0, 0);
    now += 400000000;
    motion_fusion_trials();
    motion_calibration();

    // Cross multiple ring wraps, including irregular transport times,
    // pinned and lagged clocks, delay slew, stale reports and dither.
    dm_motion direct = {.dir = {1,0,0,0,1,0,0,0,1}};
    const char *delays[] = {"auto", "4.5", "0", "40", "99", "-1"};
    const char *noise[] = {"1", "0", "0.2,2.4", "0.5", "-1", "bad"};
    const char *axes[] = {"z,x,y", "-y,x,z", "x,y,-z", "x,x,y", "+X, -Z, y", ""};
    for (int i = 0; i < 412; ++i) {
        if (!(i % 19)) {
            unsigned j = (i / 19) % 6;
            setenv("DM_IMU_DELAY", delays[j], 1);
            setenv("DM_SIX_DELAY", delays[5-j], 1);
            setenv("DM_IMU_NOISE", noise[j], 1);
            setenv("DM_IMU_AXES", axes[j], 1);
            setenv("DM_IMU_ACC_SIGN", j & 1 ? "1" : "-1", 1);
            setenv("DM_IMU_GYRO_SIGN", j & 2 ? "1" : "-1", 1);
            imu_env_reread();
        }
        motion_clock_pinned = i % 31 == 0;
        motion_lag_ns = i % 6 * 200000;
        now += (i % 17 + 1) * 1200000;
        direct.acc[1] = (i % 13 - 6) * 0.0625f;
        direct.gyro[0] = (i % 7 - 3) * 0.125f;
        direct.angle[2] = i * 0.25f;
        if (i == 203) now += 65000000;
        dm_pad_motion(0, &direct);
        motion_read(h, i % 24 + 1);
    }
    dm_pad_motion(0, NULL);
    motion_clock_pinned = 0;
    motion_lag_ns = 0;
    setenv("DM_SIX_DELAY", "0", 1);
    imu_env_reread();
    now += 1500000000;
    dm_motion_set_switch(0, (float[]){0,1,0}, zero);
    motion_read(h, 4);
    now += 400000000;
    now = now / 5000000 * 5000000;
    dm_stick_motion_set(1);
    assert(dm_stick_motion_enabled());
    dm_input_set(0, 0, 0, 32767, 0);
    h_hid_SixState(&current, &h);
    for (int i = 0; i < 200; ++i) {
        now += 5000000;
        h_hid_SixState(&current, &h);
        assert(fabsf(current.angle[1] - (i+1)*0.0025f) < 0.00001f);
        assert(fabsf(current.acc[0] - sinf((i+1)*0.005f*(float)M_PI)) < 0.00001f);
    }
    dm_stick_motion_set(0);
    dm_joy_attach(0, 3);
    for (int i = 0; i < 204; ++i) {
        now += 10000000;
        dm_motion_set_joy(0, 0, (float[]){1,0,0}, zero, now);
        dm_motion_set_joy(0, 1, (float[]){0,1,0}, zero, now);
        motion_read(i & 1 ? 5 : 0x10005, i % 9 + 1);
    }
    dm_motion_clear_joy(0, 0);
    dm_joy_attach(0, 2);
    motion_read(5, 4);
    motion_read(0x10005, 4);
    dm_joy_attach(0, 0);
    dm_motion_clear_joy(0, 1);
    h_hid_SixStop(&h);
    h_hid_FusionFin();
    assert(!h_hid_ImuDisable() && !h_hid_ImuIs() && !h_hid_ImuDisable());
}
