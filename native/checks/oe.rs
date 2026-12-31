//! Compare the two implementations in separate processes so their full tables
//! can be resolved by guest symbol. No call may replace the test process.
use crate::game_profile::{dm_game_cur, dm_game_set_override};
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    path::PathBuf,
    ptr,
    sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering::SeqCst},
};

type Text = *const c_char;
type Ptr = *mut c_void;

#[repr(C)]
struct Entry {
    name: Text,
    handler: *const c_void,
    reason: Text,
    alias: Text,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        size: *mut usize,
    ) -> *const u8;
    fn dm_focus_now() -> i32;
    fn dm_focus_seen() -> i32;
    fn dm_focus_in_since() -> u64;
    fn dm_focus_set(st: i32);
    fn dm_applet_enter(name: Text);
    fn dm_applet_leave();
    fn dm_opmode() -> i32;
    fn dm_set_opmode(mode: i32);
    fn dm_oe_teardown();
    fn dm_oe_wake_teardown();
    fn dm_oe_request_exit(done: extern "C" fn()) -> i32;
    fn arm32_pop_notification() -> u32;
    fn alarm(secs: u32) -> u32;
}

static BACKGROUND: AtomicI32 = AtomicI32::new(0);
static GUEST: AtomicUsize = AtomicUsize::new(0);
static EVENT: AtomicUsize = AtomicUsize::new(0);
static SIGNALED: AtomicI32 = AtomicI32::new(0);
static FROZEN: AtomicI32 = AtomicI32::new(0);
static WAITS: AtomicI32 = AtomicI32::new(0);
static TOUCH: AtomicI32 = AtomicI32::new(-1);
static MOVES: AtomicI32 = AtomicI32::new(0);
static QUITS: AtomicI32 = AtomicI32::new(0);
static TIME: AtomicU64 = AtomicU64::new(0);
static TV: AtomicI32 = AtomicI32::new(0);

fn sp() -> usize {
    let p;
    unsafe { core::arch::asm!("mov {}, sp",out(reg) p, options(nostack,nomem)) };
    p
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr.abs_diff(GUEST.load(SeqCst)) < 65536)
}
#[unsafe(no_mangle)]
extern "C" fn hle_bind_system_event(p: Ptr, auto: i32) {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    assert!(!p.is_null());
    if auto == 1 {
        assert_eq!(EVENT.swap(p.addr(), SeqCst), 0);
    } else {
        assert_eq!(auto, 0);
    }
}
#[unsafe(no_mangle)]
extern "C" fn hle_destroy_system_event(_: Ptr) {
    panic!("unexpected concurrent binding")
}
#[unsafe(no_mangle)]
extern "C" fn hle_signal_system_event(p: Ptr) {
    assert_eq!(EVENT.load(SeqCst), p.addr());
    SIGNALED.store(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn hle_clear_system_event(p: Ptr) {
    assert_eq!(EVENT.load(SeqCst), p.addr());
    SIGNALED.store(0, SeqCst);
}
extern "C" fn wait_system_event(event: Ptr) {
    assert_eq!(EVENT.load(SeqCst), event.addr());
    // SDK wait must run directly on the caller stack for guest suspension.
    assert_eq!(dm_guest_as_contains(sp()) != 0, GUEST.load(SeqCst) != 0);
    match WAITS.fetch_add(1, SeqCst) {
        0 => (), // first wake is spurious
        1 => unsafe { dm_focus_set(2) },
        _ => panic!("missing notification"),
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: Text) -> Ptr {
    assert_eq!(
        unsafe { CStr::from_ptr(name) },
        c"_ZN2nn2os15WaitSystemEventEPNS0_15SystemEventTypeE"
    );
    wait_system_event as Ptr
}
#[unsafe(no_mangle)]
extern "C" fn guest_clock_freeze_for(reason: i32, on: i32) {
    if reason == 1 {
        transition(if on != 0 { 1 } else { 4 });
    } else {
        assert_eq!(reason, 5);
        FROZEN.store(on, SeqCst);
    }
}
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    TIME.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_touch_mode_change() {
    assert_eq!(TOUCH.swap(unsafe { dm_opmode() }, SeqCst), -1);
}
#[unsafe(no_mangle)]
extern "C" fn dm_hid_opmode_changed() {
    assert_eq!(TOUCH.swap(-1, SeqCst), 1 - unsafe { dm_opmode() });
    MOVES.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_ounce() -> i32 {
    i32::from(TV.load(SeqCst) > 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_vi_docked_res(w: *mut i32, h: *mut i32) -> i32 {
    let tv = TV.load(SeqCst);
    if tv < 2 {
        return 0;
    }
    unsafe {
        *w = tv * 16;
        *h = tv * 9;
    }
    1
}
extern "C" fn done() {
    QUITS.fetch_add(1, SeqCst);
}

macro_rules! unreachable_callback {
    ($name:ident($($arg:ty),*) $(-> $ret:ty)?) => {
        #[unsafe(no_mangle)]
        extern "C" fn $name($(_: $arg),*) $(-> $ret)? {panic!(stringify!($name))}
    };
}
unreachable_callback!(front_fullscreen_handoff()->i32);
unreachable_callback!(front_before_exec());
unreachable_callback!(save_sync_choice_used()->i32);
unreachable_callback!(save_store_release_all());
unreachable_callback!(dm_account_pushed_users()->u32);
// Verify that the GPU, clock and audio are suspended and resumed in
// reverse order, with focus explicitly restored only after audio resumes.
fn transition(previous: i32) {
    assert_eq!(unsafe { dm_focus_now() }, 3);
    assert_eq!(BACKGROUND.fetch_add(1, SeqCst), previous);
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_suspend(on: i32) {
    transition(if on != 0 { 0 } else { 5 });
}
#[unsafe(no_mangle)]
extern "C" fn dm_gfx_suspend(on: i32) {
    transition(if on != 0 { 2 } else { 3 });
}

unreachable_callback!(dm_gfx_quit_begin());
unreachable_callback!(dm_host_shutdown(Text));
unreachable_callback!(dm_host_shutdown_then(Text, Option<unsafe extern "C" fn(Ptr)>, Ptr));

pub fn run() {
    let mut size = 0;
    let mut table = BTreeMap::new();
    // SAFETY: the linker supplies the same array shape consumed by the host.
    unsafe {
        alarm(45);
        let base = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        )
        .cast::<Entry>();
        assert!(!base.is_null() && base.is_aligned());
        assert_eq!(size, size_of::<[Entry; 67]>());
        for e in std::slice::from_raw_parts(base, 67) {
            assert!(
                !e.name.is_null()
                    && !e.reason.is_null()
                    && !e.handler.is_null()
                    && e.alias.is_null()
            );
            assert!(
                table
                    .insert(
                        CStr::from_ptr(e.name),
                        (e.handler, CStr::from_ptr(e.reason))
                    )
                    .is_none()
            );
        }
    }
    for (name, (_, reason)) in &table {
        println!("{name:?} {reason:?}");
    }
    macro_rules! hook {
        ($name:expr,($($arg:ty),*) $(-> $ret:ty)?)=>{
            std::mem::transmute::<*const c_void,unsafe extern "C" fn($($arg),*) $(-> $ret)?>(table[$name].0)
        }
    }

    let file = std::env::var_os("DM_LAUNCH_PARAM").is_some();
    let control = PathBuf::from(std::env::var_os("HOME").unwrap()).join("control.nacp");
    let mut nacp = vec![0; 0x3030];
    // SAFETY: all hooks below use the scalar C signatures from hle_oe.c.
    // Owned inputs outlive each synchronous call. The profile override is
    // removed after teardown and before the local record goes out of scope.
    unsafe {
        let op = hook!(c"_ZN2nn2oe16GetOperationModeEv",()->i32);
        let perf = hook!(c"_ZN2nn2oe18GetPerformanceModeEv",()->i32);
        let set_op = hook!(
            c"_ZN2nn2oe42SetOperationModeChangedNotificationEnabledEb",
            (u32)
        );
        let set_perf = hook!(
            c"_ZN2nn2oe44SetPerformanceModeChangedNotificationEnabledEb",
            (u32)
        );
        let scale = hook!(c"_ZN2nn2oe23GetCurrentGraphicsScaleEv",()->i32);
        let display = hook!(
            c"_ZN2nn2oe27GetDefaultDisplayResolutionEPiS1_",
            (*mut i32, *mut i32)
        );
        let display_event = hook!(
            c"_ZN2nn2oe38GetDefaultDisplayResolutionChangeEventEPNS_2os11SystemEventE",
            (Ptr)
        );
        let config =
            hook!(c"_ZN2nn2oe27GetPerformanceConfigurationENS0_15PerformanceModeE",(i32)->i32);
        let overclock = hook!(c"_ZN2nn2oe21IsCpuOverclockEnabledEv",()->u32);
        let set_clock = hook!(c"_ZN2nn2oe22SetCpuOverclockEnabledEb", (u32));
        let focus = hook!(c"_ZN2nn2oe20GetCurrentFocusStateEv",()->i32);
        let set_focus = hook!(
            c"_ZN2nn2oe20SetFocusHandlingModeENS0_17FocusHandlingModeE",
            (i32)
        );
        let logo = hook!(c"_ZN2nn2oe35EnableStartupLogoDisappearedMessageEv", ());
        let event = hook!(c"_ZN2nn2oe27GetNotificationMessageEventEv",()->Ptr);
        let pop = hook!(c"_ZN2nn2oe25TryPopNotificationMessageEPj",(*mut u32)->u32);
        let blocking = hook!(c"_ZN2nn2oe22PopNotificationMessageEv",()->u32);
        let lock = hook!(c"_ZN2nn2oe31EnterExitRequestHandlingSectionEv", ());
        let unlock = hook!(c"_ZN2nn2oe31LeaveExitRequestHandlingSectionEv", ());
        let sleep_begin = hook!(c"_ZN2nn2oe29BeginAutoSleepDisabledSectionEv", ());
        let sleep_end = hook!(c"_ZN2nn2oe27EndAutoSleepDisabledSectionEv", ());
        let sleep_off = hook!(c"_ZN2nn2oe19IsAutoSleepDisabledEv",()->u32);
        let extend = hook!(
            c"_ZN2nn2oe38SetUserInactivityDetectionTimeExtendedEb",
            (u32)
        );
        let extend_long = hook!(
            c"_ZN2nn2oe44SetUserInactivityDetectionTimeExtendedUnsafeEb",
            (u32)
        );
        let extended = hook!(c"_ZN2nn2oe37IsUserInactivityDetectionTimeExtendedEv",()->u32);
        let inactivity = hook!(c"_ZN2nn2oe43GetUserInactivityDetectionTimeExtensionModeEv",()->i32);
        let aruid = hook!(c"_ZN2nn6applet23GetAppletResourceUserIdEv",()->u64);
        let desired = hook!(c"_ZN2nn2oe18GetDesiredLanguageEv",()->u64);
        let region = hook!(c"_ZN2nn2oe13GetRegionCodeEv",()->i32);
        let launch =
            hook!(c"_ZN2nn2oe21TryPopLaunchParameterEPmPvm",(*mut usize,*mut u8,usize)->u32);
        let previous = hook!(c"_ZN2nn2oe23GetPreviousProgramIndexEv",()->i32);
        let device = hook!(c"_ZN2nn2oe17GetPseudoDeviceIdEPNS_4util4UuidE", (*mut u8));

        if std::env::var_os("DM_OE_SCRIPT").is_some() {
            assert_eq!(op(), 1);
            set_focus(1);
            event();
            // The final operation mode change follows the scripted foreground
            // transition. Its HID callback gives the test a completion fence.
            while MOVES.load(SeqCst) < 2 {
                std::thread::yield_now();
            }
            assert_eq!(BACKGROUND.load(SeqCst), 6);
            assert_eq!((focus(), op(), SIGNALED.load(SeqCst)), (1, 1, 1));
            assert_eq!(blocking(), 15);
            assert_eq!(SIGNALED.load(SeqCst), 0);
            dm_oe_teardown();
            return;
        }
        let defaults = *dm_game_cur();
        for i in 0..512u32 {
            let x = (i / 2).wrapping_mul(0x9e37_79b9);
            let mut game = defaults;
            game.opmode = (x & 1) as i32;
            game.perf_boost = (x >> 2 & 1) as i32;
            game.launch_param = c"lang8 f32:1.5 u32:0xdeadbeef hex:abcd".as_ptr();
            dm_game_set_override(&game);
            let flag = (1u32 << ((i / 2) % 23)) | (x & 0xf8000);
            nacp[0x302c..].copy_from_slice(&flag.to_le_bytes());
            std::fs::write(&control, &nacp[..nacp.len() - usize::from(i % 32 < 2)]).unwrap();
            GUEST.store(if i % 2 == 1 { sp() } else { 0 }, SeqCst);
            TIME.store(u64::from(x) + 1, SeqCst);
            // Exercise every remaining returning signature. The three
            // program handoffs never return and are checked by table only.
            for name in [
                c"_ZN2nn2oe17EnableCrashReportEv",
                c"_ZN2nn2oe18DisableCrashReportEv",
                c"_ZN2nn2oe20SwitchLcdBacklightOnEv",
                c"_ZN2nn2oe21SwitchLcdBacklightOffEv",
                c"_ZN2nn2oe32BeginPresentPhotographedContentsEv",
                c"_ZN2nn2oe30EndPresentPhotographedContentsEv",
                c"_ZN2nn2oe41ExitApplicationAndGoBackToInStoreDemoMenuEv",
                c"_ZN2nn2oe17FinishStartupLogoEv",
                c"_ZN2nn2oe15EnableRecordingEv",
                c"_ZN2nn2oe16DisableRecordingEv",
                c"_ZN2nn2oe13MuteRecordingEv",
                c"_ZN2nn2oe15UnmuteRecordingEv",
                c"_ZN2nn2oe16EnableScreenShotEv",
                c"_ZN2nn2oe17DisableScreenShotEv",
                c"_ZN2nn2oe23BeginBlockingHomeButtonEv",
                c"_ZN2nn2oe21EndBlockingHomeButtonEv",
                c"_ZN2nn2oe33EnableAlbumImageTakenNotificationEv",
                c"_ZN2nn2oe34DisableAlbumImageTakenNotificationEv",
            ] {
                hook!(name, ())();
            }
            for name in [
                c"_ZN2nn2oe19IsTensorRtSupportedEv",
                c"_ZN2nn2oe24IsInStoreDemoModeEnabledEv",
                c"_ZN2nn2oe26IsLanguageSelectionLimitedEv",
            ] {
                assert_eq!(hook!(name,()->u32)(), 0);
            }
            for name in [
                c"_ZN2nn2oe29SetScreenShotImageOrientationENS_5album16ImageOrientationE",
                c"_ZN2nn2oe24SetAlbumImageOrientationENS_5album16ImageOrientationE",
                c"_ZN2nn2oe22SetCopyrightVisibilityEb",
                c"_ZN2nn2oe27SetPerformanceConfigurationEi",
                c"_ZN2nn2gs3sdk26SetGraphicsFrameLengthModeENS1_23GraphicsFrameLengthModeE",
            ] {
                hook!(name, (i32))((x & 3) as i32);
            }
            for name in [
                c"_ZN2nn2oe28SetResumeNotificationEnabledEb",
                c"_ZN2nn2oe42SetGraphicsScaleChangedNotificationEnabledEb",
            ] {
                hook!(name, (u32))(x);
            }
            let mut dummy = [0xa5u8; 64];
            for name in [
                c"_ZN2nn2oe23EnableGamePlayRecordingEPvm",
                c"_ZN2nn2oe30InitializeCopyrightFrameBufferEPvm",
            ] {
                hook!(name, (Ptr, usize))(dummy.as_mut_ptr().cast(), dummy.len());
            }
            hook!(
                c"_ZN2nn2oe17SetCopyrightImageEPKvmiiiiNS0_16WindowOriginModeE",
                (*const c_void, usize, i32, i32, i32, i32, i32)
            )(dummy.as_ptr().cast(), dummy.len(), 0, 0, 4, 4, 0);
            assert_eq!(dummy, [0xa5; 64]);
            hook!(
                c"_ZN2nn2oe27SetPerformanceConfigurationENS0_15PerformanceModeEi",
                (i32, i32)
            )(game.opmode, x as i32);
            hook!(
                c"_ZN2nn2oe40SendServerMaintenanceOverlayNotificationENS_4time9PosixTimeES2_",
                (i64, i64)
            )(i64::from(x), i64::from(x) + 1);

            TV.store([0, 1, 160, 240][(x >> 4 & 3) as usize], SeqCst);
            assert_eq!((op(), perf()), (game.opmode, game.perf_boost | game.opmode));
            assert_eq!(scale(), if file { 0 } else { 2 });
            assert_eq!(previous(), if file { 16 } else { -1 });
            assert_eq!(
                (aruid(), inactivity(), overclock(), sleep_off()),
                (0x80, 0, 0, 0)
            );
            set_clock(x);
            assert_eq!(overclock(), x & 255);
            extend(x);
            assert_eq!((extended(), inactivity()), (x & 1, (x & 1) as i32));
            extend_long(!x);
            assert_eq!(inactivity(), 2 * ((!x & 1) as i32));
            sleep_end();
            sleep_begin();
            sleep_begin();
            sleep_end();
            assert_eq!(sleep_off(), 1);
            if x & 4 == 0 {
                sleep_end();
                assert_eq!(sleep_off(), 0);
            }
            let mut id = [0xa5u8; 18];
            device(id.as_mut_ptr().add(1));
            assert_eq!((id[0], id[17]), (0xa5, 0xa5));
            let mut data = [0xa5u8; 32];
            let mut size = 99;
            assert_eq!(
                launch(&mut size, data.as_mut_ptr(), data.len()),
                u32::from(i == 0)
            );
            assert_eq!(
                size,
                if i == 0 {
                    if file { 16 } else { 18 }
                } else {
                    0
                }
            );
            let (mut w, mut h) = (0, 0);
            display(&mut w, &mut h);
            display(ptr::null_mut(), &mut h);
            let mut stub = [0u64; 16];
            display_event(stub.as_mut_ptr().cast());
            println!(
                "{i} {id:?} {data:?} {w} {h} {} {} {}",
                config(x as i32 % 3),
                desired(),
                region()
            );

            let mut msg = 777;
            assert_eq!(
                (
                    focus(),
                    dm_focus_now(),
                    dm_focus_seen(),
                    dm_focus_in_since()
                ),
                (1, 1, 1, 0)
            );
            if x & 16 != 0 {
                logo();
            }
            let ev = event();
            assert_eq!(event(), ev);
            assert_eq!(ev.addr(), EVENT.load(SeqCst));
            if x & 16 != 0 {
                assert_eq!(SIGNALED.load(SeqCst), 1);
                assert_eq!(blocking(), 95);
            }
            dm_oe_wake_teardown();
            assert_eq!(SIGNALED.load(SeqCst), 1);
            assert_eq!((pop(&mut msg), msg, SIGNALED.load(SeqCst)), (0, 777, 0));

            let m = (x >> 6 & 3) as i32;
            set_focus(m);
            dm_applet_enter(c"one".as_ptr());
            dm_applet_enter(c"two".as_ptr());
            assert_eq!((dm_focus_now(), focus(), dm_focus_seen()), (1, 2, 2));
            assert_eq!(FROZEN.load(SeqCst), i32::from(m == 3));
            dm_focus_set(3);
            dm_applet_leave();
            dm_focus_set(1);
            assert_eq!(dm_focus_in_since(), u64::from(x) + 1);
            assert_eq!(focus(), 2);
            dm_applet_leave();
            assert_eq!((focus(), FROZEN.load(SeqCst)), (1, 0));
            if m == 1 || m == 2 {
                assert_eq!(SIGNALED.load(SeqCst), 1);
                assert_eq!(blocking(), 15);
            }
            assert_eq!(pop(&mut msg), 0);
            let on = x & 1 != 0;
            let boost = x & 2 != 0;
            set_op(0x10000 + u32::from(on));
            set_perf(0xdead0000 + u32::from(boost));
            MOVES.store(0, SeqCst);
            dm_set_opmode(1 - game.opmode);
            dm_set_opmode(1 - game.opmode);
            dm_set_opmode(game.opmode);
            assert_eq!(MOVES.load(SeqCst), 2);
            logo();
            logo();
            if on {
                assert_eq!(blocking(), 30);
            }
            if boost {
                assert_eq!(blocking(), 31);
            }
            assert_eq!(arm32_pop_notification(), 95);
            assert_eq!(SIGNALED.load(SeqCst), 1);
            assert_eq!(blocking(), 95);
            assert_eq!(SIGNALED.load(SeqCst), 0);

            assert_eq!(dm_oe_request_exit(done), 0);
            lock();
            lock();
            assert_eq!(dm_oe_request_exit(done), 1);
            assert_eq!(dm_oe_request_exit(done), 1);
            assert_eq!(blocking(), 4);
            assert_eq!(SIGNALED.load(SeqCst), 0);
            unlock();
            assert_eq!(QUITS.load(SeqCst), 0);
            unlock();
            unlock();
            assert_eq!(QUITS.swap(0, SeqCst), 1);
            set_focus(1);
            WAITS.store(0, SeqCst);
            assert_eq!(blocking(), 15);
            assert_eq!(WAITS.load(SeqCst), 2);
            GUEST.store(0, SeqCst);
            // ARM32 waits on the condition rather than a guest pointer. A
            // concurrent producer may enqueue before or after the first wait.
            let producer = std::thread::spawn(|| dm_focus_set(1));
            assert_eq!(arm32_pop_notification(), 15);
            producer.join().unwrap();
            assert_eq!(SIGNALED.load(SeqCst), 0);
            dm_oe_teardown();
            EVENT.store(0, SeqCst);
            dm_game_set_override(ptr::null());
        }
        alarm(0);
    }
}
