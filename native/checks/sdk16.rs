//! Compare actual Mach-O services against the pinned host. Fake guest memory,
//! clock deadlines and deferred callbacks keep every trial deterministic.
use crate::profile::{Game, Pair};
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    fs,
    ptr::{null, null_mut},
    sync::{
        Mutex,
        atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
};
type Ptr = *mut c_void;
type Arg = *const c_void;
type Text = *const c_char;
type Handle = *const u64;
type Worker = unsafe extern "C" fn(Ptr) -> Ptr;
type Callback = unsafe extern "C" fn(Ptr);
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct FontData {
    kind: u64,
    base: Arg,
    len: usize,
}
#[repr(C)]
struct Entry {
    name: Text,
    callback: Arg,
    reason: Text,
    alias: Text,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(header: *const u8, segment: Text, section: Text, size: *mut usize) -> Arg;
    fn dm_sdk16_teardown();
    fn dm_amiibo_scan(path: Text) -> i32;
    fn dm_amiibo_name(dst: *mut c_char, n: usize) -> i32;
    fn dm_amiibo_remove();
    fn dm_vsync_stop_all();
    fn alarm(seconds: u32) -> u32;
    fn _exit(code: i32) -> !;
}

static NOW: AtomicU64 = AtomicU64::new(1234);
static SDK: AtomicI32 = AtomicI32::new(0);
static GUEST: AtomicUsize = AtomicUsize::new(0);
static FOCUS: AtomicUsize = AtomicUsize::new(0);
static SIGNALS: AtomicUsize = AtomicUsize::new(0);
static TICKS: AtomicUsize = AtomicUsize::new(0);
static MODE: AtomicUsize = AtomicUsize::new(0);
static WORK: Mutex<Option<(Worker, usize)>> = Mutex::new(None);
static TIMER: Mutex<Option<(Callback, usize)>> = Mutex::new(None);
static FONT: AtomicUsize = AtomicUsize::new(0);

#[unsafe(no_mangle)]
static mut g_mod: Arg = null();
#[unsafe(no_mangle)]
static mut g_nmod: i32 = 2;
#[unsafe(no_mangle)]
static mut g_t0_ns: u64 = 0;
#[unsafe(no_mangle)]
static mut PROFILE: Game = unsafe { std::mem::zeroed() };
#[unsafe(no_mangle)]
extern "C" fn dm_game_cur() -> *const Game {
    &raw const PROFILE
}
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    NOW.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn test_time(_: *mut i64) -> i64 {
    1_600_000_000 + SDK.load(SeqCst) as i64 * 86400
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_major() -> i32 {
    SDK.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_game_imports(s: Text) -> i32 {
    assert_eq!(
        unsafe { CStr::from_ptr(s) },
        c"_ZN2nn6fontll24ScalableFontEngineHelper6Decode"
    );
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr.abs_diff(GUEST.load(SeqCst)) < 65536)
}
fn sp() -> usize {
    let addr;
    unsafe { core::arch::asm!("mov {}, sp",out(reg)addr,options(nomem,nostack)) };
    addr
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_enter(name: Text) {
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"shop");
    assert_eq!(FOCUS.swap(1, SeqCst), 0);
    assert_eq!(dm_guest_as_contains(sp()), 0);
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_leave() {
    assert_eq!(FOCUS.swap(0, SeqCst), 1)
}
#[unsafe(no_mangle)]
extern "C" fn module_of(pc: Arg) -> Ptr {
    assert!(!pc.is_null());
    unsafe { g_mod.cast_mut() }
}
#[unsafe(no_mangle)]
extern "C" fn dm_backtrace(fp: u64) {
    assert_ne!(fp, 0);
    assert_eq!(fp % 16, 0);
    // End the abort test before the host aborts the process.
    unsafe { _exit(0) }
}
#[unsafe(no_mangle)]
extern "C" fn dm_system_dir(_: *mut c_char, _: usize) -> Text {
    c"system".as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn dm_mii_default_charinfo(out: *mut u8) {
    unsafe { out.write_bytes(0x56, 0x58) }
}
#[unsafe(no_mangle)]
extern "C" fn hle_hid_connected_npad() -> u32 {
    SDK.load(SeqCst) as u32
}
#[unsafe(no_mangle)]
extern "C" fn hle_signal_system_event(event: Ptr) {
    assert!(event.addr() > 0 && event.addr().is_multiple_of(16));
    SIGNALS.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn hle_bind_system_event(ev: Ptr, auto: i32) {
    assert_eq!(auto, i32::from(ev.addr() == 99))
}
#[unsafe(no_mangle)]
extern "C" fn hle_system_event_binding(ev: Ptr) -> u64 {
    ev.addr() as u64
}
#[unsafe(no_mangle)]
extern "C" fn hle_signal_system_event_binding(id: u64) -> i32 {
    if id == 99 {
        let n = TICKS.fetch_add(1, SeqCst);
        println!("tick {n} {}", now_ns());
        return i32::from(n < 3);
    }
    // Re-entry must be safe at the time the reader signals a binding.
    let have = unsafe { dm_amiibo_name(null_mut(), 0) };
    println!("event {id} {have}");
    SIGNALS.fetch_add(1, SeqCst);
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_host_helper_qos(q: u32) {
    assert_eq!(q, 0x21)
}
#[unsafe(no_mangle)]
extern "C" fn test_dispatch_after_f(_: u64, _: Ptr, arg: Ptr, f: Callback) {
    *TIMER.lock().unwrap() = Some((f, arg.addr()));
}
#[unsafe(no_mangle)]
unsafe extern "C" fn test_pthread_create(th: *mut Ptr, _: Arg, f: Worker, arg: Ptr) -> i32 {
    unsafe { th.write(73 as Ptr) }
    assert!(WORK.lock().unwrap().replace((f, arg as usize)).is_none());
    0
}
#[unsafe(no_mangle)]
extern "C" fn test_pthread_detach(th: Ptr) -> i32 {
    assert_eq!(th.addr(), 73);
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn test_nanosleep(ts: *const [i64; 2], _: *mut [i64; 2]) -> i32 {
    let [s, n] = unsafe { *ts };
    let req = (s * 1_000_000_000 + n) as u64;
    NOW.fetch_add(req + req * (MODE.load(SeqCst) % 26) as u64 / 100, SeqCst);
    0
}
#[unsafe(no_mangle)]
extern "C" fn nvn_vsync_hz() -> i32 {
    if MODE.load(SeqCst) & 1 == 0 { 60 } else { 120 }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_link_wait_vsync(seen: *mut u64, timeout: u64) -> i32 {
    assert_eq!(timeout, 33_333_332);
    if MODE.load(SeqCst) & 2 == 0 {
        return 0;
    }
    unsafe { *seen += 1 }
    NOW.fetch_add(10_000_000, SeqCst);
    1
}
extern "C" fn original(this: Ptr, name: *mut c_char, data: Arg, i: u32, cap: u32) -> u32 {
    assert_eq!(this.addr(), 69);
    assert!(name.is_null());
    FONT.store(data.addr(), SeqCst);
    i.wrapping_add(cap)
}
#[unsafe(no_mangle)]
extern "C" fn guest_sym(s: Text) -> Ptr {
    assert_eq!(
        unsafe { CStr::from_ptr(s) },
        c"_ZN2nn6fontll18ScalableFontEngine8LoadFontEPcPKvjj"
    );
    original as Ptr
}
fn describe(record: FontData) {
    if record.base.is_null() {
        return;
    }
    assert!(record.len <= 1024);
    let bytes = unsafe { std::slice::from_raw_parts(record.base.cast::<u8>(), record.len) };
    println!("font {} {bytes:?}", record.kind)
}

pub fn run() {
    let mut table = BTreeMap::new();
    let mut size = 0;
    unsafe {
        alarm(45);
        let records = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        )
        .cast::<Entry>();
        assert_eq!(size, size_of::<[Entry; 80]>());
        for entry in std::slice::from_raw_parts(records, 80) {
            assert!(!entry.callback.is_null() && entry.alias.is_null());
            let key = CStr::from_ptr(entry.name).to_str().unwrap();
            let reason = CStr::from_ptr(entry.reason);
            assert!(table.insert(key, entry.callback).is_none());
            assert!(!reason.is_empty());
        }
    }
    let names = fs::read_to_string("names").unwrap();
    let mut handlers = BTreeMap::new();
    for line in names.lines() {
        let (handler, name) = line.split_once(' ').unwrap();
        handlers.insert(handler, table[name]);
    }
    assert_eq!(handlers.len(), 80);
    macro_rules! bind {
        ($name:ident, $handler:ident, ($($ty:ty),*) $(-> $ret:ty)?)=>{
            let $name=std::mem::transmute::<Arg,unsafe extern "C" fn($($ty),*) $(-> $ret)?>(handlers[stringify!($handler)]);
        }
    }
    // SAFETY: Signatures from hle_sdk16.c. The module and profile are stable
    // for the duration of the test. All events and jobs use fake bindings.
    unsafe {
        bind!(boost, h_oe_CpuBoost, (i32));
        bind!(display_version, h_oe_DispVer, (*mut c_char));
        bind!(get_volume, h_oe_GetVolBal, (*mut f32, *mut f32));
        bind!(set_volume, h_oe_SetVolBal, (f32, f32));
        bind!(active_time, h_oe_ActiveTime, () -> i64);
        bind!(calendar, h_time_ToCalUtc, (*const i64) -> u64);
        bind!(time_fini, h_time_Finalize, () -> u32);
        bind!(ctor, h_time_NcCtor, (Ptr));
        bind!(dtor, h_time_NcDtor, (Ptr));
        bind!(clock_init, h_time_NcInit, (Ptr, i32) -> u32);
        bind!(clock_start, h_time_NcStart, (Ptr) -> u32);
        bind!(clock_event, h_time_NcEvent, (Ptr) -> Ptr);
        bind!(clock_result, h_time_NcResult, (Ptr) -> u32);
        bind!(load_font, h_font_LoadFont, (Ptr, *mut c_char, Arg, u32, u32) -> u32);
        bind!(loaded, h_pl_LoadState, (i32) -> i32);
        bind!(address, h_pl_Addr, (i32) -> Arg);
        bind!(request_nx, h_pl_ReqNxFont, (Ptr, usize));
        bind!(font_size, h_pl_Size, (i32) -> usize);
        bind!(shared_fonts, h_pl_GetSharedFont, (*mut i32, *mut FontData, i32, u64) -> u32);
        bind!(builtin_nx, h_pl_BuiltInNx, (*mut FontData, i32, u32) -> u32);
        bind!(builtin_ounce, h_pl_BuiltInOunce, (*mut FontData, i32, u32) -> u32);
        bind!(set_ounce, h_pl_BuiltInSetOunce, (*mut i32, *mut FontData, *const u8, i32, u64, u32) -> u32);
        bind!(set_nx, h_pl_BuiltInSetNx, (*mut i32, *mut FontData, *const u8, i32, u64, u32) -> u32);
        bind!(is_ounce, h_pl_IsOunce, () -> u32);
        bind!(request_load, h_pl_ReqLoad, (i32));
        bind!(is_vr, h_pl_IsVr, () -> u32);
        bind!(begin_vr, h_pl_BeginVr, () -> u32);
        bind!(end_vr, h_pl_EndVr, ());
        bind!(upgrade, h_ec_ShowUpg, (i32));
        bind!(upgrade_user, h_ec_ShowUpgU, (i32, Arg));
        bind!(nfc_init, h_nfc_Init, ());
        bind!(nfc_fini, h_nfc_Fini, ());
        bind!(nfc_state, h_nfc_State, () -> i32);
        bind!(enabled, h_nfc_Enabled, () -> u32);
        bind!(nfp_init, h_nfp_Init, ());
        bind!(nfp_init_ext, h_nfp_InitExt, ());
        bind!(attach_available, h_nfp_AttachAvail, (Ptr));
        bind!(list, h_nfp_List, (*mut u64, *mut i32, i32) -> u32);
        bind!(npad, h_nfp_NpadId, (*mut u32, Handle) -> u32);
        bind!(start, h_nfp_Start, (Handle) -> u32);
        bind!(stop, h_nfp_Stop, (Handle) -> u32);
        bind!(state, h_nfp_State, (Handle) -> i32);
        bind!(tag_info, h_nfp_TagInfo, (*mut u8, Handle) -> u32);
        bind!(model_info, h_nfp_ModelInfo, (*mut u8, Handle) -> u32);
        bind!(mount, h_nfp_Mount, (Handle, i32, i32) -> u32);
        bind!(activate, h_nfp_AttachAct, (Ptr, Handle) -> u32);
        bind!(deactivate, h_nfp_AttachDeact, (Ptr, Handle) -> u32);
        bind!(mount_short, h_nfp_Mount2, (Handle, i32) -> u32);
        bind!(unmount, h_nfp_Unmount, (Handle) -> u32);
        bind!(common_info, h_nfp_CommonInfo, (*mut u8, Handle) -> u32);
        bind!(register_info, h_nfp_RegInfo, (*mut u8, Handle) -> u32);
        bind!(lib_state, h_nfp_LibState, () -> i32);
        bind!(nfp_fini, h_nfp_Fini, ());
        bind!(flush, h_nfp_Flush, (Handle) -> u32);
        bind!(open_area, h_nfp_OpenArea, (Handle, u32) -> u32);
        bind!(get_area, h_nfp_GetArea, (Ptr, *mut u64, Handle, u64) -> u32);
        bind!(set_area, h_nfp_SetArea, (Handle, Arg, u64) -> u32);
        bind!(create_area, h_nfp_CreateArea, (Handle, *const u8) -> u32);
        bind!(recreate, h_nfp_RecreateArea, (Handle, *const u8) -> u32);
        bind!(get_ext, h_nfp_GetAreaExt, (Ptr, *mut u64, Handle, u64) -> u32);
        bind!(set_ext, h_nfp_SetAreaExt, (Handle, Arg, u64) -> u32);
        bind!(ext_info, h_nfp_AreaExtInfo, (Ptr, Handle) -> u32);
        bind!(restore, h_nfp_Restore, (Handle) -> u32);
        bind!(restorer, h_nfp_Restorer, (*mut u64, Arg, Arg) -> u32);
        bind!(eraser, h_nfp_Eraser, (*mut u64, Arg, Arg) -> u32);
        bind!(nickname, h_nfp_Nick, (*mut u64, *mut u8, Ptr, Arg, Arg) -> u32);
        bind!(nickname_old, h_nfp_Nick2, (*mut u64, *mut u8, Ptr, Arg, Arg, Arg) -> u32);
        bind!(indirect, h_vi_IndirectReq, (*mut usize, *mut usize, i32, i32) -> u32);
        bind!(vsync, h_vi_VsyncEvent, (Ptr, Ptr) -> u32);
        bind!(put, h_diag_Put, (Arg, Text, usize));
        bind!(abort_empty, h_diag_Abort0, ());
        bind!(abort_result, h_diag_AbortR, (*const u32));
        bind!(backtrace, h_diag_Bt, (*mut u64, i32) -> i32);
        bind!(
            verbose_abort,
            h_diag_VAbort,
            (Text, Text, Text, i32, Arg, Arg, Text, Ptr)
        );
        bind!(symbol_name, h_diag_SymName, (*mut c_char, usize, u64) -> u64);
        bind!(lang_eq, h_set_LangEq, (*const i32, Text) -> u32);
        bind!(lang_eq_rev, h_set_LangEq2, (Text, *const i32) -> u32);
        bind!(make_lang, h_set_LangMake, (i32) -> u64);
        bind!(available, h_set_AvailLang, (*mut c_char, i32) -> i32);
        bind!(lang_count, h_set_AvailLangN, () -> i32);
        let mut modules = [0u64; 654];
        g_mod = modules.as_mut_ptr().cast();
        let bytes = std::slice::from_raw_parts_mut(modules.as_mut_ptr().cast::<u8>(), 5232);
        bytes[..3].copy_from_slice(b"sdk");
        bytes[2616..2620].copy_from_slice(b"main");
        bytes[2616 + 2320..2616 + 2323].copy_from_slice(b"abc");
        PROFILE.nversions = 2;
        PROFILE.versions[0] = Pair {
            key: c"abc".as_ptr(),
            val: c"1.2.3".as_ptr(),
        };
        PROFILE.versions[1] = Pair {
            key: c"abc".as_ptr(),
            val: c"3.2.1 extra long version".as_ptr(),
        };
        PROFILE.shared_font_ttf = -1;
        let mode = std::env::args().nth(1).unwrap();
        if mode.starts_with("abort") {
            // ASan's no-return instrumentation assumes the original thread
            // stack. The other callbacks switch stacks in both builds.
            #[cfg(not(sdk16_asan))]
            GUEST.store(sp(), SeqCst);
            match mode.as_str() {
                "abort" => abort_empty(),
                "abort_result" => abort_result(&0xf123),
                _ => verbose_abort(
                    c"fn".as_ptr(),
                    null(),
                    c"fixture".as_ptr(),
                    31,
                    (&0x4444u32 as *const u32).cast(),
                    null(),
                    c"unexpanded %s".as_ptr(),
                    null_mut(),
                ),
            }
            panic!("abort returned")
        }
        let raw = mode == "raw";
        fs::write("standard.ttf", b"standard").unwrap();
        fs::write("korean.ttf", b"other").unwrap();
        fs::write("nintendo_ext.ttf", b"extra").unwrap();
        fs::write("custom.ttf", b"custom").unwrap();
        for round in 0..256usize {
            GUEST.store(if round % 2 == 0 { 0 } else { sp() }, SeqCst);
            NOW.store(1_000_000_000 + round as u64 * 33_333_333, SeqCst);
            let started = 127 + (2 * round as u64 + u64::from(raw)) * 78_923;
            g_t0_ns = started;
            assert_eq!(active_time(), (now_ns() - started) as i64);
            MODE.store(round, SeqCst);
            let i = round as i32;
            SDK.store(
                if i == 0 {
                    if raw { 10 } else { 20 }
                } else {
                    i % 25 - 1
                },
                SeqCst,
            );
            let mut data = [0xa5u8; 272];
            let ptr = data.as_mut_ptr().add(8);
            let mut task = [0x48u8; 64];
            let task_ptr = task.as_mut_ptr().cast();
            let mut control = vec![0u8; 0x3070];
            control[0x3060..].copy_from_slice(b"0123456789abcdef");
            if round % 3 == 0 {
                control.truncate(0x3068)
            } else {
                control[0x3060 + round % 16] = 0
            }
            g_nmod = if i % 5 == 0 { 1 } else { 2 };
            fs::write("control.nacp", control).unwrap();
            boost(i);
            display_version(ptr.cast());
            let (mut a, mut b) = (0., 0.);
            set_volume(i as f32, 0.2);
            get_volume(&mut a, &mut b);
            let t = (i as i64 - 55) * 23_409_712;
            println!(
                "oe {i} {:?} {a} {b} {} {}",
                &data[..26],
                active_time(),
                calendar(&t)
            );
            ctor(task_ptr);
            assert_eq!(clock_init(task_ptr, i), 0);
            assert_eq!(clock_start(task_ptr), 0);
            assert_eq!(clock_event(task_ptr), clock_event(task_ptr));
            println!("clock {} {}", clock_result(task_ptr), time_fini());
            dtor(task_ptr);
            assert_eq!(task, [0x48u8; 64]);
            let ty = i % 10 - 2;
            request_load(ty);
            request_nx(ptr.cast(), 48);
            let font = address(ty);
            let len = font_size(ty);
            assert_eq!(loaded(ty), 1);
            describe(FontData {
                kind: ty as u64,
                base: font,
                len,
            });
            let sent = match i % 4 {
                0 => font,
                1 => font.byte_add(8),
                2 => ptr.cast_const().cast(),
                _ => null(),
            };
            println!(
                "load {}",
                load_font(69 as Ptr, null_mut(), sent, i as u32, 37)
            );
            assert_eq!(
                FONT.load(SeqCst),
                sent.addr() + if !raw && i % 4 == 0 { 8 } else { 0 }
            );
            let mut count = -8;
            let mut fonts = [FontData::default(); 8];
            let n = i % 12 - 2;
            assert_eq!(shared_fonts(&mut count, fonts.as_mut_ptr(), n, 0), 1);
            assert_eq!(count, 6);
            for record in fonts {
                describe(record)
            }
            for f in [builtin_nx, builtin_ounce] {
                assert_eq!(f(fonts.as_mut_ptr(), ty, 2), 1);
                describe(fonts[0])
            }
            let types = [1, round as u8, 3, 4, 5, 0, 19];
            for f in [set_ounce, set_nx] {
                fonts.fill(FontData::default());
                count = -1;
                let ok = f(&mut count, fonts.as_mut_ptr(), types.as_ptr(), n, 0, 0);
                println!("set {ok} {count}");
                for record in fonts {
                    describe(record)
                }
            }
            upgrade(i);
            upgrade_user(i, null());
            println!("platform {} {} {}", is_ounce(), is_vr(), begin_vr());
            end_vr();
            nfc_init();
            assert_eq!(nfc_state(), 1);
            if i % 2 == 0 {
                nfp_init()
            } else {
                nfp_init_ext()
            }
            assert_eq!(lib_state(), 1);
            let mut h = 0;
            let mut pad = 0;
            attach_available(7 as Ptr);
            assert_eq!(list(&mut h, &mut count, n), 0);
            assert_eq!(npad(&mut pad, &h), 0);
            println!("reader {count} {h} {pad} {}", enabled());
            assert_eq!(activate(5 as Ptr, &h), 0);
            assert_eq!(deactivate(6 as Ptr, &h), 0);
            assert_eq!(start(&h), 0);
            println!("missing {} {}", tag_info(ptr, &h), state(&h));
            let mut scan = vec![round as u8; 520 + round % 61];
            scan[12..16].copy_from_slice(&[0xf1, 0x10, 0xff, 0xee]);
            scan[0x5b] = 2;
            let path = c"synthetic.tag.bin".as_ptr();
            fs::write("synthetic.tag.bin", &scan[..519]).unwrap();
            assert_eq!(dm_amiibo_scan(path), 0);
            fs::write("synthetic.tag.bin", &scan).unwrap();
            assert_eq!(dm_amiibo_scan(path), 1);
            assert_eq!(dm_amiibo_scan(path), -1);
            assert_eq!(activate(5 as Ptr, &h), 0);
            assert_eq!(dm_amiibo_name(ptr.cast(), round % 22), 1);
            println!(
                "name {:?} {} {}",
                &data[..33],
                model_info(ptr, &h),
                enabled()
            );
            assert_eq!(tag_info(ptr, &h), 0);
            println!("tag {:?}", &data[..97]);
            assert_eq!(mount(&h, i, 3), 0);
            println!(
                "mounted {} {} {}",
                state(&h),
                mount_short(&h, 0),
                restore(&h)
            );
            for f in [model_info, common_info, register_info] {
                data.fill(0xa5);
                assert_eq!(f(ptr, &h), 0);
                println!("info {data:?}");
            }
            let mut size = 0;
            let id = 0xdead_0000 + round as u32;
            let mut info = [u64::from(id), scan.as_ptr() as u64, round as u64 % 217];
            let init = info.as_mut_ptr().cast::<u8>();
            println!(
                "new {} {} {}",
                open_area(&h, id),
                create_area(&h, null()),
                create_area(&h, init)
            );
            assert_eq!(open_area(&h, id), 0);
            println!(
                "area {} {} {}",
                create_area(&h, init),
                set_area(&h, null(), 1),
                set_area(&h, scan.as_ptr().cast(), round as u64)
            );
            if round % 3 == 0 {
                NOW.fetch_add(700_000_000, SeqCst);
            }
            println!("commit {} {} {}", state(&h), flush(&h), unmount(&h));
            if state(&h) == 3 {
                assert_eq!(dm_amiibo_scan(path), 1)
            }
            assert_eq!(mount_short(&h, 0), 0);
            println!("open {} {}", open_area(&h, id ^ 1), open_area(&h, id));
            data.fill(0xa5);
            assert_eq!(get_area(ptr.cast(), &mut size, &h, round as u64), 0);
            println!("get {size} {data:?}");
            info[0] += 1;
            assert_eq!(recreate(&h, info.as_ptr().cast()), 0);
            println!(
                "replace {} {} {} {} {size}",
                open_area(&h, id + 1),
                get_ext(null_mut(), &mut size, &h, 0),
                set_ext(&h, null(), 0),
                ext_info(null_mut(), &h)
            );
            println!(
                "applets {} {} {} {}",
                restorer(&mut h, null(), null()),
                eraser(&mut h, null(), null()),
                nickname(&mut h, ptr, null_mut(), null(), null()),
                nickname_old(&mut h, ptr.add(1), null_mut(), null(), null(), null())
            );
            let (callback, generation) = TIMER.lock().unwrap().take().unwrap();
            if i % 2 == 0 {
                dm_amiibo_remove()
            }
            NOW.fetch_add(501_000_000, SeqCst);
            callback(generation as Ptr);
            println!("off {} {} {}", state(&h), enabled(), stop(&h));
            nfp_fini();
            nfc_fini();
            assert_eq!(nfc_state() + lib_state(), 0);

            let (mut len, mut align) = (0, 0);
            assert_eq!(indirect(&mut len, &mut align, i * 17 - 5, i * 93 - 5), 0);
            println!("image {len} {align}");
            TICKS.store(0, SeqCst);
            assert_eq!(vsync(99 as Ptr, null_mut()), 0);
            assert_eq!(vsync(99 as Ptr, null_mut()), 0);
            let (worker, arg) = WORK.lock().unwrap().take().unwrap();
            if i == 255 {
                dm_vsync_stop_all()
            }
            worker(arg as Ptr);
            assert_eq!(TICKS.load(SeqCst), if i == 255 { 0 } else { 4 });
            put(null(), c"trace\n".as_ptr(), 7);
            println!(
                "diag {} {}",
                backtrace(&mut size, i),
                symbol_name(ptr.cast(), round, i as u64)
            );
            for lang in -2..22 {
                let code = make_lang(lang);
                let other = i % 21;
                let name = (&raw const code).cast();
                println!(
                    "lang {code} {} {}",
                    lang_eq(&other, name),
                    lang_eq_rev(name, &other)
                );
            }
            data.fill(0x46);
            println!(
                "codes {} {} {data:?}",
                lang_count(),
                available(ptr.cast(), i % 35 - 4)
            );
            println!("signals {}", SIGNALS.load(SeqCst));
            dm_sdk16_teardown();
        }
    }
}
