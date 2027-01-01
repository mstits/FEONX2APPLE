//! Descriptor, timing-page and malformed-layout checks on inert images.
use super::*;
use std::{env, mem::offset_of};

unsafe extern "C" {
    static mut dm_fps_state: *mut u8;
    static mut dm_fps_step_max: i32;
    static mut g_key18: usize;
    static mut g_keytls: usize;
    static mut g_keytlr: usize;
    static mut g_keygate: usize;
    fn dm_fps_state_apply();
    fn dm_fps_cut_active() -> i32;
}

fn image(name: &str) {
    let mut image = vec![0; 0x18000];
    word(&mut image, 4, 0x40);
    put(&mut image, 0x40, *b"MOD0");
    word(&mut image, 0x44, 0xc0);
    word(&mut image, 0x4c, 0x7fc0);
    dynamic(&mut image, &[(6, 0x300), (5, 0x318), (0, 0)]);
    image[0x800..0xa00].fill(0xaf);
    image[0x8000..0x14000].fill(0x7d);
    fs::write(format!("{name}.patched.bin"), image).unwrap();
}

fn header(n: usize, module: usize) -> String {
    let keys = [
        "UE_MALLOC_VT",
        "UE_MALLOC_SLOT",
        "UE_MALLOC_OBJ",
        "UE_MALLOC_CUT",
        "UE_MALLOC_CUT_INSN",
        "FPS_TARGET_PTR",
        "LANOIRE_RENDER_SKIP",
        "FPS_TARGET_FIELD",
        "FPS_LOW_RATE_FLAG",
        "FPS_INTERVAL_U8",
        "FPS_MODE_U8",
        "FPS_MODE_I32",
        "FROMSOFT_FLIPPER_TABLE",
        "FROMSOFT_FLIPPER_COUNT",
        "NLG_LIMIT_MS",
        "CRITERION_MODE_OFF",
        "CRITERION_STEP_PTR",
        "CRITERION_TICKS_OFF",
        "CRY_MAXFPS",
        "CRY_RENDER_PERIOD",
        "MONOLITH_INTERVAL",
        "UE_FIXED_RATE_PTR",
        "UE_FIXED_RATE_FIELD",
        "UE_FIXED_RATE_FLAG",
        "UNITY_TARGET_FPS",
        "UNITY_NVN_COUNT",
        "UNITY_NVN_PERIOD",
        "UNITY_QS_PTR",
        "UNITY_QS_IDX",
        "UNITY_QS_ARR",
        "UNITY_QS_SIZE",
        "UNITY_QS_VSYNC",
        "FALLBACK_COUNT",
        "IGNORED_EXTENSION",
    ];
    let timing = [
        "FPS_STATE_OFF",
        "FPS_STARTUP_INTERVAL",
        "FPS_CUT_MODE",
        "LIQUID_RENDER_PERIOD",
    ];
    let mode = (n + module) % 3;
    let start = (n * 23 + module * 41) % 2045;
    let mut h = format!(
        "# ARCH\t64\n# TEXT_END\t{:x}\n# RO_OFF\t4000\n# DATA_OFF\t6000\n\
        # KEY_PAGE_OFF\t8000\n# KEY_PAGE_SIZE\t4000\n\
        # KEY_K18_IDX\t{start}\n# KEY_KTLS_IDX\t{}\n# KEY_KTLR_IDX\t{}\n# KEY_KGATE_IDX\t{}\n",
        0x2000 + 4 * n,
        start + 1,
        start + 2,
        start + 3
    );
    if mode == 0 {
        h.push_str("# PATCH_OFF\t14000\n");
    } else {
        h.push_str("# PATCH_OFF\t-10000\n# IMAGE_SIZE\t18000\n# FILE_IMAGE_LEN\t8000\n");
        if mode == 2 {
            h.push_str("# BACK_OFF\t14000\n# BACK_LEN\t4000\n")
        }
    }
    writeln!(
        h,
        "# {}\tc000\n# CHEAT_STATE_OFF\t10000\n# RENDER_SCALE\t{:x}\n\
        # STEP_MAX\t{:x}\n# FRAME_STEP_120\t{}\n# NATIVE_FPS_BLOCKED\t{}\n\
        # MOVIE_NATIVE_COLOR_KEYS\t{}\n# FPS_TARGET_F32\t{}\n\
        # FPS_TARGET_COPIES\t{}\n# UNITY_NVN_SINGLE_VBLANK\t{}",
        timing[module],
        n % 4,
        n % 6,
        (n / 7) % 2,
        u8::from(n.is_multiple_of(11)),
        n % 3,
        n % 4,
        n % 6,
        n % 5
    )
    .unwrap();
    writeln!(h, "# BUILD_ID\t{n:08x}ABCDEF0123456789abcdef01").unwrap();
    for (i, key) in keys.into_iter().enumerate() {
        writeln!(
            h,
            "# {key}\t{:x}",
            0x1ffffffffusize + 400 * n + 50 * module + i
        )
        .unwrap();
    }
    for i in 0..n % 9 {
        writeln!(h, "# UE_CVAR:test{n}.{i}\t{:x}", 0x6400 + i * 16).unwrap()
    }
    for i in 0..n % 33 {
        let len = 1 + (i + n) % 16;
        write!(h, "# ALIAS_CUT\t{:x}\t", 0x800 + i * 16).unwrap();
        for j in 0..len {
            write!(h, "{:02x}", (n + i + j) % 256).unwrap()
        }
        writeln!(h, "\t{}", "aF".repeat(len)).unwrap();
    }
    h
}

fn environment(key: &str, value: &str) {
    // SAFETY: these trials run single-threaded before the observer starts.
    unsafe {
        if value.is_empty() {
            env::remove_var(key)
        } else {
            env::set_var(key, value)
        }
    }
}
pub(super) fn trials() {
    const NAMES: [&str; 4] = ["layout", "interval", "cut", "period"];
    const FPS: [&str; 7] = ["", "0", "30", "40", "60", "-1", "60xyz"];
    const SCALE: [&str; 9] = ["", ".5", "0.75", "1", "2", "3", "NaN", ".499", "1x"];
    const DYNAMIC: [&str; 5] = ["", "0", "1", "01", "other"];
    let old = unsafe { GAME.fps_target };
    let mut checksum = 0u64;
    for name in NAMES {
        image(name)
    }
    for n in 0..240usize {
        for (i, name) in NAMES.iter().enumerate() {
            fs::write(format!("{name}.fixups.tsv"), header(n, i)).unwrap();
        }
        let profile = (n / 7 % 3) as i32 * 30;
        unsafe { GAME.fps_target = profile }
        environment("DM_FPS_TARGET", FPS[n % 7]);
        environment("DM_RENDER_SCALE", SCALE[n % 9]);
        environment("DM_DYNAMIC_RESOLUTION", DYNAMIC[n % 5]);
        reset_gates();
        if n % 13 != 0 {
            let gates = format!(
                "malformed row\n0x20 spin 0 0\n{:x} svc {} {:x}\n",
                0x1000 + 4 * n,
                n as i32 - 100,
                0xab00 + n
            );
            fs::write("cut.gates.tsv", gates).unwrap();
        } else if let Err(e) = fs::remove_file("cut.gates.tsv") {
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        }
        load(&NAMES, 4);
        // SAFETY: load_modules published all four test images and their
        // shared state. No observer is running during these layout checks.
        unsafe {
            let state = dm_fps_state;
            assert!(g_nmod == 4 && state == (*g_mod).base.add(0xc000));
            assert!(dm_fps_step_max == (n % 6) as i32);
            let gates = GATES;
            assert_eq!(gates.count, if n % 13 != 0 { 2 } else { 0 });
            if gates.count != 0 {
                assert_eq!(
                    gates.ret,
                    ((*g_mod.add(2)).base.addr() + 0x1000 + 4 * n) as u64
                );
                assert_eq!(gates.original, (0xab00 + n) as u64);
                assert_eq!(CStr::from_bytes_until_nul(&gates.kind).unwrap(), c"svc");
                assert_eq!(gates.arg, n as i32 - 100);
            }
            dm_fps_state_apply();
            let target = [profile, 0, 30, 40, 60, -1, 60][n % 7];
            let ticks = n / 7 % 2;
            let effective = if target == 40 && ticks == 0 {
                30
            } else {
                target.max(0)
            };
            let mut scale = SCALE[n % 9].parse::<f32>().unwrap_or(1.0);
            if !(0.5..=((n % 4).max(1) as f32)).contains(&scale) {
                scale = 1.0
            }
            assert_eq!(*state.cast::<f32>(), effective as f32);
            assert_eq!(*state.add(0x10).cast::<f32>(), scale);
            assert_eq!(
                *state.add(0x38).cast::<u32>(),
                if ticks == 1 { 120 } else { 0 }
            );
            assert_eq!(*state.add(0x40).cast::<u32>(), u32::from(n % 5 == 2));
            assert_eq!(dm_fps_cut_active(), i32::from(n % 11 != 0));
            assert_eq!(
                *(*g_mod.add(3)).base.add(0xc000).cast::<f32>(),
                1000.0f32 / 30.0
            );
            for i in 0..4 {
                let m = g_mod.add(i);
                let base = (*m).base;
                let fill = if (n + i).is_multiple_of(3) { 0x7d } else { 0 };
                let interval = match target {
                    60 => 1,
                    30 => 2,
                    _ => 0,
                };
                if i == 1 {
                    assert_eq!(*base.add(0xc000), if n % 11 != 0 { interval } else { fill })
                }
                if i == 2 {
                    assert_eq!(
                        *base.add(0xc000),
                        if n % 11 != 0 {
                            u8::from(target == 60)
                        } else {
                            fill
                        }
                    )
                }
                assert_eq!(*base.add(0x10000), 0);
                assert_eq!(*base.add(0x10fff), 0);
                assert_eq!(*base.add(0x11000), fill);
                assert_eq!((*m).n_ue_cvar as usize, n % 9);
                assert_eq!((*m).n_alias_cut as usize, n % 33);
                assert_eq!((*m).key_idx[0] as usize, (n * 23 + i * 41) % 2045);
                let slots = base.add(0x8000).cast::<usize>();
                for (idx, key) in (*m)
                    .key_idx
                    .into_iter()
                    .zip([g_key18, g_keytls, g_keytlr, g_keygate])
                {
                    assert_eq!(*slots.add(idx as usize), key * 8);
                }
                assert_eq!(*slots.add(((*m).key_idx[0] as usize + 4) % 2048), 0);
                // calloc initializes the address-free descriptor region.
                for j in offset_of!(Module, text_end)..offset_of!(Module, dynamic) {
                    checksum = checksum
                        .wrapping_mul(257)
                        .wrapping_add(u64::from(*m.cast::<u8>().add(j)));
                }
            }
            dm_modules_teardown();
            assert!(dm_fps_state.is_null() && dm_fps_step_max == 0 && dm_fps_cut_active() == 0);
        }
    }
    for key in ["DM_FPS_TARGET", "DM_RENDER_SCALE", "DM_DYNAMIC_RESOLUTION"] {
        environment(key, "")
    }
    unsafe { GAME.fps_target = old }
    println!("loader layout: 240 sessions, 960 modules, {checksum:016x}");
}

// Each trial must reach the expected fatal loader diagnostic in a fresh process.
pub(super) fn malformed(id: usize) -> ! {
    let suffix = [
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
        "# ARCH\t20\n# TR_CODE_SIZE\t80\n# IMAGE_SIZE\t18000\n# FILE_IMAGE_LEN\t8000\n# FPS_CUT_MODE\t10000\n",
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
    ];
    assert!((1..=suffix.len()).contains(&id));
    image("badlayout");
    fs::write("badlayout.fixups.tsv", header(0, 0) + suffix[id - 1]).unwrap();
    load(&["badlayout"], 1);
    panic!("malformed layout accepted")
}
