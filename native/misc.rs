// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Add-on content, offline shop, text filter, parental controls, GameShare
//! and GameChat. Each registration switches to the host stack, including
//! first calls that scan directories or look up the guest SDK vtable.
use crate::force::{Entry, service};
use core::ffi::{c_char, c_void};
use core::ptr::null_mut;
use std::ffi::{CStr, CString};
use std::fmt::Write;
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Text = *const c_char;
const OK: u32 = 0;
const FAIL: u32 = 0x2a2;

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn dm_applet_enter(name: Text);
    fn dm_applet_leave();
    fn hle_bind_system_event(event: Ptr, autoclear: i32);
    fn hle_signal_system_event(event: Ptr);
    fn dm_net_enabled() -> i32;
    fn guest_sym(name: Text) -> Ptr;
    fn module_of(address: Arg) -> Ptr;
    fn dm_native_image_blank(width: u32, height: u32) -> u32;
    fn dm_native_image_blank_free(handle: u32);
}

// Guest output buffers may be unaligned. Keep optional outputs nullable.
unsafe fn put<T: Copy>(out: *mut T, value: T) {
    if !out.is_null() {
        unsafe { out.write_unaligned(value) };
    }
}

extern "C" fn noop() {}
extern "C" fn ignore(_: Ptr) {}
extern "C" fn ignore_arg(_: Arg) {}
extern "C" fn ignore_mode(_: i32) {}
extern "C" fn ignore_flag(_: u32) {}
extern "C" fn success() -> u32 {
    OK
}
extern "C" fn success_arg(_: Arg) -> u32 {
    OK
}
extern "C" fn success_object(_: Ptr) -> u32 {
    OK
}
extern "C" fn success_mode(_: i32) -> u32 {
    OK
}
extern "C" fn success_flag(_: u32) -> u32 {
    OK
}
extern "C" fn one(_: Ptr) -> u32 {
    1
}
extern "C" fn zero() -> u32 {
    0
}
extern "C" fn zero_arg(_: Arg) -> u32 {
    0
}
extern "C" fn zero_flag(_: u32) -> u32 {
    0
}

// N and N.img refer to the same index. Publish only a complete, sorted
// snapshot, even with concurrent callers or more than 2000 directory entries.
fn contents() -> &'static [i32] {
    static CONTENTS: OnceLock<Box<[i32]>> = OnceLock::new();
    CONTENTS.get_or_init(|| {
        let mut seen = [false; 2001];
        let path;
        let reason = if std::env::var_os("DM_AOC_OWNED").is_some_and(|v| v == "0") {
            c"DM_AOC_OWNED=0"
        } else if let Some(dir) = std::env::var_os("DM_AOC_DIR").filter(|v| !v.is_empty()) {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let raw = name.as_bytes();
                    let digits = raw.strip_suffix(b".img").unwrap_or(raw);
                    if matches!(digits.first(), Some(b'1'..=b'9'))
                        && let Ok(s) = std::str::from_utf8(digits)
                        && let Ok(index @ 1..=2000) = s.parse::<usize>()
                    {
                        seen[index] = true;
                    }
                }
            }
            // Environment strings cannot contain an interior NUL.
            path = CString::new(dir.as_bytes()).unwrap();
            &path
        } else {
            c"no DM_AOC_DIR"
        };
        let mut found = Vec::new();
        let mut list = String::new();
        for (index, present) in seen.into_iter().enumerate() {
            if present {
                if !list.is_empty() {
                    list.push(',');
                }
                let _ = write!(list, "{index}");
                found.push(index as i32);
            }
        }
        let list = CString::new(list).unwrap();
        unsafe {
            dm_log(
                c"[dm] aoc: reporting %d add-on contents {%s} (%s)".as_ptr(),
                found.len() as i32,
                list.as_ptr(),
                reason.as_ptr(),
            );
        }
        found.into_boxed_slice()
    })
}
extern "C" fn count_content() -> i32 {
    contents().len() as i32
}
unsafe extern "C" fn list_content(out: *mut i32, offset: i32, count: i32) -> i32 {
    let page = contents().get(offset.max(0) as usize..).unwrap_or_default();
    let n = page.len().min(count.max(0) as usize);
    if n > 0 && !out.is_null() {
        unsafe {
            out.cast::<u8>()
                .copy_from_nonoverlapping(page.as_ptr().cast(), n * size_of::<i32>())
        };
    }
    n as i32
}
unsafe extern "C" fn bind(event: Ptr) {
    unsafe { hle_bind_system_event(event, 0) };
}
unsafe extern "C" fn quiet_event(event: Ptr) -> u32 {
    unsafe { bind(event) };
    OK
}
unsafe extern "C" fn lost_error(_: *const i32, count: i32) {
    unsafe {
        dm_applet_enter(c"error".as_ptr());
        dm_log(
            c"[dm] aoc::ShowAddOnContentLostError (%d entries) (cut)".as_ptr(),
            count,
        );
        dm_applet_leave();
    }
}

// Borrowed event storage has process lifetime. Only the host event service
// touches the bytes, and the purchase event survives all finalize/init pairs.
#[repr(C, align(16))]
struct Event([u8; 0x80]);

extern "C" fn purchased() -> Ptr {
    static mut EVENT: Event = Event([0; 0x80]);
    static BOUND: Once = Once::new();
    let event = (&raw mut EVENT).cast();
    BOUND.call_once(|| unsafe { bind(event) });
    event
}
extern "C" fn pop(_: Ptr) -> u32 {
    0
}

macro_rules! shop {
    ($name:ident, $line:expr) => {
        extern "C" fn $name() {
            unsafe {
                dm_applet_enter(c"shop".as_ptr());
                dm_log($line.as_ptr());
                dm_applet_leave();
            }
        }
    };
}
shop!(show_shop, c"[dm] ec::ShowShopAddOnContentList (cut)");
shop!(
    addons,
    c"[dm] ec::ShowShopAddOnContentList (cut): the host has no shop"
);
shop!(
    app_info,
    c"[dm] ec::ShowShopApplicationInformation (cut): the host has no shop"
);
shop!(
    subscriptions,
    c"[dm] ec::ShowShopSubscriptionList (cut): the host has no shop"
);
shop!(
    subscription,
    c"[dm] ec::ShowShopSubscriptionDetails (cut): the host has no shop"
);
shop!(
    consumables,
    c"[dm] ec::ShowShopConsumableItemList (cut): the host has no shop"
);
shop!(
    consumable,
    c"[dm] ec::ShowShopConsumableItemDetail (cut): the host has no shop"
);
shop!(
    enter_code,
    c"[dm] ec::ShowShopEnterCodeScene (cut): the host has no shop"
);
shop!(
    product,
    c"[dm] ec::ShowShopProductDetails (cut): the host has no shop"
);
shop!(
    products,
    c"[dm] ec::ShowShopProductList (cut): the host has no shop"
);

// ShopServiceAccessor::Initialize is local. Only Request needs connectivity.
// Keep live addresses outside the guest's uninitialized mutex/handle storage.
const REQUEST_NOT_ACCEPTED: u32 = 0x70a4;
const UNATTACHED: u32 = 0x190a4;

fn accessors() -> MutexGuard<'static, Vec<usize>> {
    static LIVE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    LIVE.lock().unwrap_or_else(|poison| poison.into_inner())
}
extern "C" fn library_init(_: Ptr, _: usize) -> u32 {
    OK
}
extern "C" fn clear_accessors() {
    accessors().clear();
}
extern "C" fn forget(object: Ptr) {
    if !object.is_null() {
        let mut live = accessors();
        if let Some(i) = live.iter().position(|&addr| addr == object.addr()) {
            live.swap_remove(i);
        }
    }
}
extern "C" fn initialize(object: Ptr, _: Arg) -> u32 {
    if object.is_null() {
        return FAIL;
    }
    let mut live = accessors();
    if !live.contains(&object.addr()) && live.try_reserve(1).is_ok() {
        live.push(object.addr());
    }
    OK
}
extern "C" fn finalize(object: Ptr) -> u32 {
    forget(object);
    OK
}
extern "C" fn available(object: Arg) -> u32 {
    u32::from(!object.is_null() && accessors().contains(&object.addr()))
}
extern "C" fn request(_: Ptr, _: Ptr, _: Arg, _: i32, _: Text, _: Arg, _: i64) -> u32 {
    REQUEST_NOT_ACCEPTED
}
extern "C" fn completion(_: Ptr) -> Ptr {
    static mut EVENT: Event = Event([0; 0x80]);
    let event = (&raw mut EVENT).cast();
    unsafe { hle_signal_system_event(event) };
    event
}
unsafe extern "C" fn response_size(_: Ptr, size: *mut usize) -> u32 {
    unsafe { put(size, 0) };
    UNATTACHED
}
extern "C" fn response(_: Ptr, _: Ptr, _: usize) -> u32 {
    UNATTACHED
}
extern "C" fn error_code(_: Arg) -> u64 {
    0
}

// The SDK layout varies. Match methods by their SDK addresses, retaining
// the two ABI header words and any already-bound host implementations.
const VIRTUAL_SLOTS: usize = 40;
type Vtable = [usize; VIRTUAL_SLOTS + 2];

extern "C" fn filter_init(_: Ptr, _: Ptr, _: u64) -> u32 {
    OK
}
extern "C" fn mask_mode(_: Ptr, _: i32) {}
unsafe extern "C" fn check_words(_: Ptr, masks: *mut u32, _: u32, _: *mut Text, n: u64) -> u32 {
    if !masks.is_null() {
        if n > (isize::MAX as usize / size_of::<u32>()) as u64 {
            return FAIL;
        }
        unsafe {
            masks
                .cast::<u8>()
                .write_bytes(0, n as usize * size_of::<u32>())
        };
    }
    OK
}
unsafe extern "C" fn mask(_: Ptr, count: *mut i32, _: Ptr, _: u32) -> u32 {
    unsafe { put(count, 0) };
    OK
}
fn build_vtable() -> Option<Vtable> {
    let sdk = unsafe { guest_sym(c"_ZTVN2nn3ngc15ProfanityFilterE".as_ptr()).cast::<usize>() };
    if sdk.is_null() {
        unsafe {
            dm_log(
                c"[dm] [RED] ProfanityFilter: the SDK has no vtable symbol; objects keep none"
                    .as_ptr(),
            )
        };
        return None;
    }
    let methods: [(&CStr, Arg); 10] = [
        (c"_ZN2nn3ngc15ProfanityFilterD1Ev", ignore as Arg),
        (c"_ZN2nn3ngc15ProfanityFilterD0Ev", ignore as Arg),
        (c"_ZN2nn3ngc15ProfanityFilter8FinalizeEv", ignore as Arg),
        (
            c"_ZN2nn3ngc15ProfanityFilter17GetContentVersionEv",
            one as Arg,
        ),
        (
            c"_ZN2nn3ngc15ProfanityFilter19CheckProfanityWordsEPjjPPKcm",
            check_words as Arg,
        ),
        (
            c"_ZN2nn3ngc15ProfanityFilter19CheckProfanityWordsEPjjPPKDsm",
            check_words as Arg,
        ),
        (
            c"_ZN2nn3ngc15ProfanityFilter19CheckProfanityWordsEPjjPPKtm",
            check_words as Arg,
        ),
        (
            c"_ZN2nn3ngc15ProfanityFilter24MaskProfanityWordsInTextEPiPcj",
            mask as Arg,
        ),
        (
            c"_ZN2nn3ngc15ProfanityFilter24MaskProfanityWordsInTextEPiPDsj",
            mask as Arg,
        ),
        (
            c"_ZN2nn3ngc15ProfanityFilter24MaskProfanityWordsInTextEPiPtj",
            mask as Arg,
        ),
    ];
    let addresses = methods.map(|(name, method)| {
        (
            unsafe { guest_sym(name.as_ptr()) } as usize,
            method as usize,
        )
    });
    let mut table = [0; VIRTUAL_SLOTS + 2];
    let mut slots = 0;
    let mut named = 0;
    // The loader supplies an SDK table ending at the first small value or
    // another guest module. Avoid looking past that marker.
    unsafe {
        let owner = module_of(sdk.cast());
        table[0] = sdk.read_unaligned();
        table[1] = sdk.add(1).read_unaligned();
        for (i, slot) in table.iter_mut().enumerate().skip(2) {
            let address = sdk.add(i).read_unaligned();
            if address < 0x10000 {
                break;
            }
            let module = module_of(address as Arg);
            *slot = if module == owner {
                if let Some((_, method)) =
                    addresses.iter().find(|(original, _)| *original == address)
                {
                    named += 1;
                    *method
                } else {
                    success as Arg as usize
                }
            } else if module.is_null() {
                address
            } else {
                break;
            };
            slots += 1;
        }
        dm_log(c"[dm] ngc: ProfanityFilter host vtable of %d slots (%d matched to the class's methods)".as_ptr(), slots, named);
    }
    Some(table)
}
unsafe extern "C" fn filter_ctor(object: Ptr) {
    static TABLE: OnceLock<Option<Vtable>> = OnceLock::new();
    if let Some(table) = TABLE.get_or_init(build_vtable) {
        unsafe { put(object.cast(), table.as_ptr().add(2)) };
    }
}

extern "C" fn resolve(_: Ptr, _: Arg) -> u32 {
    FAIL
}
extern "C" fn communication() -> u32 {
    u32::from(unsafe { dm_net_enabled() } != 0)
}
extern "C" fn check_communication(_: u32) -> u32 {
    communication()
}

// GameShare has no connected guests, but the SDK reports configured masks.
extern "C" fn stream_memory(_: i32, _: i32, _: i32) -> u32 {
    0x1000
}
extern "C" fn stream_init(_: i32, _: i32, _: Ptr, _: usize) -> u32 {
    OK
}
extern "C" fn no_window(_: i32) -> Ptr {
    null_mut()
}
extern "C" fn connection_event() -> Ptr {
    static mut EVENT: Event = Event([0; 0x80]);
    let event = (&raw mut EVENT).cast();
    unsafe { bind(event) };
    event
}
unsafe extern "C" fn connection_state(out: *mut u32) {
    unsafe { put(out, 0) };
}
macro_rules! setting {
    ($state:ident, $get:ident, $set:ident) => {
        static $state: AtomicU32 = AtomicU32::new(0);
        extern "C" fn $get() -> u32 {
            $state.load(SeqCst)
        }
        extern "C" fn $set(value: u32) {
            $state.store(value, SeqCst);
        }
    };
}
setting!(STYLES, styles, set_styles);
setting!(HOLD, hold, set_hold);
setting!(FEATURES, features, set_features);
extern "C" fn no_states(_: Ptr, _: i32, _: Arg) -> i32 {
    0
}
extern "C" fn no_handles(_: Ptr, _: i32, _: Arg, _: u32) -> i32 {
    0
}
unsafe extern "C" fn vibration_info(out: *mut u64, _: Arg) {
    unsafe { put(out, 0) };
}
extern "C" fn mouse_handle(_: Arg, _: Arg) -> u32 {
    0
}

// GameChat stores up to four native blank image handles at the start of
// each local or remote 0xe0-byte object. The caller's work page stays idle.
const MAGIC: u32 = 0x6d43_6d44;
#[repr(C)]
struct Video {
    magic: u32,
    count: u32,
    images: [u32; 4],
}
const _: () = assert!(size_of::<Video>() <= 0xe0);
extern "C" fn video_size(_: i32, _: i32, _: i32) -> usize {
    0x1000
}
unsafe extern "C" fn video_init(object: Ptr, w: i32, h: i32, n: i32, _: Ptr, _: usize) {
    let video = object.cast::<Video>();
    unsafe { object.cast::<u8>().write_bytes(0, 0xe0) };
    if !(32..=1920).contains(&w) || !(32..=1080).contains(&h) || !(1..=4).contains(&n) {
        unsafe {
            dm_log(
                c"[dm] [RED] chat: camera video storage %dx%d x%d is out of the SDK's range"
                    .as_ptr(),
                w,
                h,
                n,
            )
        };
        return;
    }
    // Publish the header before allocating the handles, as on the SDK path.
    unsafe {
        (&raw mut (*video).magic).write_unaligned(MAGIC);
        (&raw mut (*video).count).write_unaligned(n as u32);
        for i in 0..n as usize {
            let handle = dm_native_image_blank(w as u32, h as u32);
            (&raw mut (*video).images[i]).write_unaligned(handle);
        }
    }
}
unsafe fn image_count(video: *const Video) -> usize {
    // Only an initialized object has a readable count and image array.
    if unsafe { (&raw const (*video).magic).read_unaligned() } != MAGIC {
        return 0;
    }
    unsafe { (&raw const (*video).count).read_unaligned().min(4) as usize }
}
unsafe extern "C" fn video_fini(object: Ptr) {
    let video = object.cast::<Video>();
    unsafe {
        for i in 0..image_count(video) {
            dm_native_image_blank_free((&raw const (*video).images[i]).read_unaligned());
        }
        object.cast::<u8>().write_bytes(0, 0xe0);
    }
}
unsafe extern "C" fn video_image(object: Arg, i: i32) -> u32 {
    let video = object.cast::<Video>();
    if (i as usize) < unsafe { image_count(video) } {
        return unsafe { (&raw const (*video).images[i as usize]).read_unaligned() };
    }
    0
}

#[repr(C)]
struct Uid(u64, u64);
extern "C" fn chatting_uid() -> Uid {
    Uid(0, 0)
}
extern "C" fn room_info(_: Ptr) -> u32 {
    static LOG: Once = Once::new();
    LOG.call_once(|| unsafe {
        dm_log(c"[dm] chat: GetRoomInfo with no chat room: fails".as_ptr())
    });
    FAIL
}
extern "C" fn camera_mode() -> i32 {
    0
}
unsafe extern "C" fn local_mode(mode: *mut u8) -> u32 {
    unsafe { put(mode, 0) };
    OK
}
extern "C" fn audio_levels(_: Ptr, _: i32, _: Arg, _: i32) -> i32 {
    0
}
extern "C" fn photo(_: Ptr, _: u32) {}

// The VI recording layer and GameChat virtual camera use the same distinct
// native window identity. NVN drops its frames without pacing the display.
#[unsafe(no_mangle)]
extern "C" fn dm_native_window_offscreen_handle() -> Ptr {
    static mut WINDOW: u8 = 0;
    (&raw mut WINDOW).cast()
}
#[unsafe(no_mangle)]
extern "C" fn dm_native_window_offscreen(native: Arg) -> i32 {
    i32::from(native == dm_native_window_offscreen_handle())
}
extern "C" fn camera_window(_: Arg) -> u64 {
    dm_native_window_offscreen_handle() as u64
}
extern "C" fn next_local(_: Ptr, _: Ptr, _: i32, _: Ptr) -> u32 {
    FAIL
}
extern "C" fn next_remote(_: Ptr, _: Ptr, _: i32, _: Ptr, _: Arg) -> u32 {
    FAIL
}

static ZOOM: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
extern "C" fn zoom() -> f32 {
    f32::from_bits(ZOOM.load(SeqCst))
}
extern "C" fn set_zoom(value: f32) -> u32 {
    ZOOM.store(value.to_bits(), SeqCst);
    OK
}
extern "C" fn show_play(_: i32, _: u32) -> u32 {
    OK
}
unsafe extern "C" fn read_audio(out: *mut usize, _: Ptr, _: usize, _: Arg) -> u32 {
    unsafe { put(out, 0) };
    OK
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_misc_services: [Entry; 152] = [
    // Add-on content and shop applets
    service!(c"_ZN2nn3aoc17CountAddOnContentEv", c"add-on content count: length of the owned index list (DM_AOC_DIR)", count_content() -> i32),
    service!(c"_ZN2nn3aoc16ListAddOnContentEPiii", c"add-on content list: the owned index list", list_content(*mut i32, i32, i32) -> i32),
    service!(c"_ZN2nn3aoc31GetAddOnContentListChangedEventEPNS_2os11SystemEventE", c"add-on content change event, out of scope; bound to a kernel event, never signalled (the game polls it with TryWait and aborts if it is uninitialized)", bind(Ptr)),
    service!(c"_ZN2nn2ec24ShowShopAddOnContentListEv", c"shop applet, out of scope; cut: no-op", show_shop()),
    service!(c"_ZN2nn2ec24InitializePurchasedEventEv", c"offline purchased-item queue is empty", noop()),
    service!(c"_ZN2nn2ec27InitializeAllPurchasedEventEv", c"offline purchased-item queue is empty for every application", noop()),
    service!(c"_ZN2nn2ec27InitializeAllPurchasedEventERKNS_13ApplicationIdE", c"offline purchased-item queue is empty for this application", ignore_arg(Arg)),
    service!(c"_ZN2nn2ec22FinalizePurchasedEventEv", c"offline purchased-item queue has no service session to close", noop()),
    service!(c"_ZN2nn2ec17GetPurchasedEventEv", c"borrow the offline queue's unsignalled event", purchased() -> Ptr),
    service!(c"_ZN2nn2ec20PopPurchasedItemInfoEPNS0_17PurchasedItemInfoE", c"no offline purchases to pop", pop(Ptr) -> u32),
    service!(c"_ZN2nn2ec20PopPurchasedItemInfoEPNS0_27PurchasedItemInfoForPrivateE", c"no private offline purchases to pop", pop(Ptr) -> u32),
    service!(c"_ZN2nn2ec24ShowShopAddOnContentListENS_13ApplicationIdE", c"shop applet, out of scope; cut: no-op", addons()),
    service!(c"_ZN2nn2ec24ShowShopAddOnContentListENS_13ApplicationIdERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", addons()),
    service!(c"_ZN2nn2ec24ShowShopAddOnContentListERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", addons()),
    service!(c"_ZN2nn2ec30ShowShopApplicationInformationENS_13ApplicationIdE", c"shop applet, out of scope; cut: no-op", app_info()),
    service!(c"_ZN2nn2ec30ShowShopApplicationInformationENS_13ApplicationIdERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", app_info()),
    service!(c"_ZN2nn2ec24ShowShopSubscriptionListENS_13ApplicationIdE", c"shop applet, out of scope; cut: no-op", subscriptions()),
    service!(c"_ZN2nn2ec24ShowShopSubscriptionListENS_13ApplicationIdERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", subscriptions()),
    service!(c"_ZN2nn2ec24ShowShopSubscriptionListENS_13ApplicationIdERKNS0_8CourseIdE", c"shop applet, out of scope; cut: no-op", subscriptions()),
    service!(c"_ZN2nn2ec24ShowShopSubscriptionListENS_13ApplicationIdERKNS0_8CourseIdERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", subscriptions()),
    service!(c"_ZN2nn2ec26ShowShopConsumableItemListENS_13ApplicationIdE", c"shop applet, out of scope; cut: no-op", consumables()),
    service!(c"_ZN2nn2ec26ShowShopConsumableItemListENS_13ApplicationIdERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", consumables()),
    service!(c"_ZN2nn2ec28ShowShopConsumableItemDetailENS_13ApplicationIdERKNS0_12ConsumableIdENS0_5NsUidE", c"shop applet, out of scope; cut: no-op", consumable()),
    service!(c"_ZN2nn2ec28ShowShopConsumableItemDetailENS_13ApplicationIdERKNS0_12ConsumableIdENS0_5NsUidERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", consumable()),
    service!(c"_ZN2nn2ec22ShowShopEnterCodeSceneEv", c"shop applet, out of scope; cut: no-op", enter_code()),
    service!(c"_ZN2nn2ec22ShowShopEnterCodeSceneERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", enter_code()),
    service!(c"_ZN2nn2ec22ShowShopProductDetailsENS0_5NsUidE", c"shop applet, out of scope; cut: no-op", product()),
    service!(c"_ZN2nn2ec22ShowShopProductDetailsENS0_5NsUidERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", product()),
    service!(c"_ZN2nn2ec19ShowShopProductListEPKNS0_5NsUidEiPKc", c"shop applet, out of scope; cut: no-op", products()),
    service!(c"_ZN2nn2ec19ShowShopProductListEPKNS0_5NsUidEiPKcRKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", products()),
    service!(c"_ZN2nn2ec30ShowShopApplicationInformationEv", c"shop applet, out of scope; cut: no-op", app_info()),
    service!(c"_ZN2nn2ec30ShowShopApplicationInformationERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", app_info()),
    service!(c"_ZN2nn2ec24ShowShopSubscriptionListEv", c"shop applet, out of scope; cut: no-op", subscriptions()),
    service!(c"_ZN2nn2ec24ShowShopSubscriptionListERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", subscriptions()),
    service!(c"_ZN2nn2ec24ShowShopSubscriptionListERKNS0_8CourseIdE", c"shop applet, out of scope; cut: no-op", subscriptions()),
    service!(c"_ZN2nn2ec24ShowShopSubscriptionListERKNS0_8CourseIdERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", subscriptions()),
    service!(c"_ZN2nn2ec26ShowShopConsumableItemListEv", c"shop applet, out of scope; cut: no-op", consumables()),
    service!(c"_ZN2nn2ec26ShowShopConsumableItemListERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", consumables()),
    service!(c"_ZN2nn2ec28ShowShopConsumableItemDetailERKNS0_12ConsumableIdENS0_5NsUidE", c"shop applet, out of scope; cut: no-op", consumable()),
    service!(c"_ZN2nn2ec28ShowShopConsumableItemDetailERKNS0_12ConsumableIdENS0_5NsUidERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", consumable()),
    service!(c"_ZN2nn2ec27ShowShopSubscriptionDetailsERKNS0_8CourseIdENS0_5NsUidERKNS_7account10UserHandleE", c"shop applet, out of scope; cut: no-op", subscription()),
    // ShopServiceAccessor and AsyncResponse
    service!(c"_ZN2nn2ec33InitializeForShopServiceAccessorsEPvm", c"shop service accessors' library init (nim:eca); succeeds offline", library_init(Ptr, usize) -> u32),
    service!(c"_ZN2nn2ec31FinalizeForShopServiceAccessorsEv", c"shop service accessors' library finalize: clears live accessors", clear_accessors()),
    service!(c"_ZN2nn2ec19ShopServiceAccessorC1Ev", c"shop service accessor constructor: tracks availability off-struct", forget(Ptr)),
    service!(c"_ZN2nn2ec19ShopServiceAccessorD1Ev", c"shop service accessor destructor: clears availability", forget(Ptr)),
    service!(c"_ZN2nn2ec19ShopServiceAccessor10InitializeERKNS0_11ShopServiceE", c"shop service accessor init: local nim:eca handle creation succeeds offline", initialize(Ptr, Arg) -> u32),
    service!(c"_ZN2nn2ec19ShopServiceAccessor8FinalizeEv", c"shop service accessor finalize: clears availability", finalize(Ptr) -> u32),
    service!(c"_ZNK2nn2ec19ShopServiceAccessor11IsAvailableEv", c"shop service accessor availability: true between Initialize and Finalize", available(Arg) -> u32),
    service!(c"_ZN2nn2ec19ShopServiceAccessor7RequestEPNS1_13AsyncResponseERKNS_7account3UidENS0_11ShopService6MethodEPKcRKNS1_8PostDataENS_8TimeSpanE", c"shop request: offline (ResultInternetRequestNotAccepted)", request(Ptr, Ptr, Arg, i32, Text, Arg, i64) -> u32),
    service!(c"_ZN2nn2ec19ShopServiceAccessor13AsyncResponseC1Ev", c"shop async response: no request (cut)", ignore(Ptr)),
    service!(c"_ZN2nn2ec19ShopServiceAccessor13AsyncResponseD1Ev", c"shop async response: nothing to detach (cut)", ignore(Ptr)),
    service!(c"_ZN2nn2ec19ShopServiceAccessor13AsyncResponse8FinalizeEv", c"shop async response: nothing to finalize (cut)", ignore(Ptr)),
    service!(c"_ZN2nn2ec19ShopServiceAccessor13AsyncResponse4WaitEv", c"shop async response: already complete (cut)", ignore(Ptr)),
    service!(c"_ZN2nn2ec19ShopServiceAccessor13AsyncResponse7TryWaitEv", c"shop async response: complete at once (cut)", one(Ptr) -> u32),
    service!(c"_ZN2nn2ec19ShopServiceAccessor13AsyncResponse8GetEventEv", c"shop async response: completion event already signalled (cut)", completion(Ptr) -> Ptr),
    service!(c"_ZN2nn2ec19ShopServiceAccessor13AsyncResponse7GetSizeEPm", c"shop async response: no attached request (cut)", response_size(Ptr, *mut usize) -> u32),
    service!(c"_ZN2nn2ec19ShopServiceAccessor13AsyncResponse3GetEPvm", c"shop async response: no attached request (cut)", response(Ptr, Ptr, usize) -> u32),
    service!(c"_ZN2nn2ec19ShopServiceAccessor13AsyncResponse6CancelEv", c"shop async response: nothing to cancel (cut)", ignore(Ptr)),
    service!(c"_ZNK2nn2ec19ShopServiceAccessor13AsyncResponse12GetErrorCodeEv", c"shop async response: no error code (cut)", error_code(Arg) -> u64),
    service!(c"_ZN2nn3aoc25ShowAddOnContentLostErrorEPKii", c"add-on content lost error applet; the host only logs it", lost_error(*const i32, i32)),
    // Text filter
    service!(c"_ZN2nn3ngc15ProfanityFilter17GetContentVersionEv", c"offline word list version is nonzero", one(Ptr) -> u32),
    service!(c"_ZN2nn3ngc15ProfanityFilterC1Ev", c"profanity filter, the word list is in a system save; the host builds none and gives the object a host vtable", filter_ctor(Ptr)),
    service!(c"_ZN2nn3ngc15ProfanityFilterD1Ev", c"profanity filter", ignore(Ptr)),
    service!(c"_ZN2nn3ngc15ProfanityFilter10InitializeEPvm", c"profanity filter init; the host has no word list", filter_init(Ptr, Ptr, u64) -> u32),
    service!(c"_ZN2nn3ngc15ProfanityFilter19CheckProfanityWordsEPjjPPKcm", c"profanity check; never a hit", check_words(Ptr, *mut u32, u32, *mut Text, u64) -> u32),
    service!(c"_ZN2nn3ngc15ProfanityFilter24MaskProfanityWordsInTextEPiPcj", c"profanity masking (UTF-8); nothing is masked", mask(Ptr, *mut i32, Ptr, u32) -> u32),
    service!(c"_ZN2nn3ngc15ProfanityFilter24MaskProfanityWordsInTextEPiPtj", c"profanity masking (UTF-16); nothing is masked", mask(Ptr, *mut i32, Ptr, u32) -> u32),
    service!(c"_ZN2nn3ngc15ProfanityFilter24MaskProfanityWordsInTextEPiPDsj", c"profanity masking (char16_t); nothing is masked", mask(Ptr, *mut i32, Ptr, u32) -> u32),
    service!(c"_ZN2nn3ngc15ProfanityFilter11SetMaskModeENS1_8MaskModeE", c"profanity mask mode; nothing is masked whatever the mode", mask_mode(Ptr, i32)),
    service!(c"_ZN2nn3ngc15ProfanityFilter8FinalizeEv", c"profanity filter shutdown; the host mounted no word list", ignore(Ptr)),
    // Server names and parental controls
    service!(c"_ZN2nn3nsd7ResolveEPNS0_4FqdnERKS1_", c"server name resolution, networking out of scope; cut", resolve(Ptr, Arg) -> u32),
    service!(c"_ZN2nn3nsd9ResolveExEPNS0_4FqdnERKS1_", c"server name resolution, networking out of scope; cut", resolve(Ptr, Arg) -> u32),
    service!(c"_ZN2nn4pctl32CheckFreeCommunicationPermissionEb", c"parental controls · permission to communicate with others; denied offline, allowed when DM_NETWORK is enabled", check_communication(u32) -> u32),
    service!(c"_ZN2nn4pctl25TryBeginFreeCommunicationEb", c"parental controls · communication with others; denied offline, allowed when DM_NETWORK is enabled", check_communication(u32) -> u32),
    service!(c"_ZN2nn4pctl26GetStereoVisionRestrictionEv", c"parental controls · 3D view restriction; never restricted", zero() -> u32),
    service!(c"_ZN2nn4pctl26SetStereoVisionRestrictionEb", c"parental controls · 3D view restriction; the host does not store it", ignore_flag(u32)),
    service!(c"_ZN2nn4pctl42ConfirmStereoVisionRestrictionConfigurableEv", c"parental controls · whether the 3D view restriction can be changed; yes", success() -> u32),
    service!(c"_ZN2nn4pctl53RequestStereoVisionRestrictionConfigurationPermissionEv", c"parental controls · permission to change the 3D restriction; granted at once", success() -> u32),
    service!(c"_ZN2nn4pctl20EndFreeCommunicationEv", c"parental controls · communication with others", noop()),
    service!(c"_ZN2nn4pctl28IsFreeCommunicationAvailableEv", c"parental controls · whether communication with others is available; no offline, yes when DM_NETWORK is enabled", communication() -> u32),
    service!(c"_ZN2nn4pctl33CheckAgcPermissionUnderMinimumAgeERKNS_7account3UidE", c"parental controls · a user's permission under the minimum age (SDK 22), networking out of scope; never", zero_arg(Arg) -> u32),
    service!(c"_ZN2nn4pctl27CheckStereoVisionPermissionEb", c"parental controls · stereoscopic 3D permission; the host has no VR display, not permitted", zero_flag(u32) -> u32),
    // GameShare
    service!(c"_ZN2nn10streamplay21GetRequiredMemorySizeENS0_14StreamPlayTypeENS0_13StreamingModeEi", c"streamplay work memory (stpl:u): one page, the host keeps no state in it", stream_memory(i32, i32, i32) -> u32),
    service!(c"_ZN2nn10streamplay10InitializeENS0_14StreamPlayTypeENS0_13StreamingModeEPvm", c"streamplay (stpl:u): ready, no session", stream_init(i32, i32, Ptr, usize) -> u32),
    service!(c"_ZN2nn10streamplay8FinalizeEv", c"streamplay (stpl:u): nothing to release", noop()),
    service!(c"_ZN2nn10streamplay24CreateIndividualDisplaysEi", c"guest displays: none (no guest)", ignore_mode(i32)),
    service!(c"_ZN2nn10streamplay25DestroyIndividualDisplaysEv", c"guest displays: none (no guest)", noop()),
    service!(c"_ZN2nn10streamplay21GetNativeWindowHandleENS0_7GuestIdE", c"guest window: none (no guest)", no_window(i32) -> Ptr),
    service!(c"_ZN2nn10streamplay30GetConnectionStateChangedEventEv", c"streamplay connection state event: bound, never signaled", connection_event() -> Ptr),
    service!(c"_ZN2nn10streamplay18GetConnectionStateEPNS0_15ConnectionStateE", c"streamplay connection state: not connected (0)", connection_state(*mut u32)),
    service!(c"_ZN2nn10streamplay29SetSupportedGuestNpadStyleSetENS_4util10BitFlagSetILi32ENS_3hid12NpadStyleTagEEE", c"guest pad styles: kept for the getter", set_styles(u32)),
    service!(c"_ZN2nn10streamplay29GetSupportedGuestNpadStyleSetEv", c"guest pad styles: what the game set", styles() -> u32),
    service!(c"_ZN2nn10streamplay23SetGuestNpadJoyHoldTypeENS_3hid15NpadJoyHoldTypeE", c"guest Joy-Con hold type: kept for the getter", set_hold(u32)),
    service!(c"_ZN2nn10streamplay23GetGuestNpadJoyHoldTypeEv", c"guest Joy-Con hold type: what the game set", hold() -> u32),
    service!(c"_ZN2nn10streamplay25SetSupportedHidFeatureSetENS_4util10BitFlagSetILi32ENS0_13HidFeatureTagEEE", c"guest hid features: kept for the getter", set_features(u32)),
    service!(c"_ZN2nn10streamplay25GetSupportedHidFeatureSetEv", c"guest hid features: what the game set", features() -> u32),
    service!(c"_ZN2nn10streamplay19GetGuestPadStyleSetERKNS0_10GuestPadIdE", c"guest pad style: none (no guest)", zero_arg(Arg) -> u32),
    service!(c"_ZN2nn10streamplay17GetGuestPadStatesEPNS0_13GuestPadStateINS_3hid16NpadFullKeyStateEEEiRKNS0_10GuestPadIdE", c"guest pad states: none (no guest)", no_states(Ptr, i32, Arg) -> i32),
    service!(c"_ZN2nn10streamplay17GetGuestPadStatesEPNS0_13GuestPadStateINS_3hid17NpadHandheldStateEEEiRKNS0_10GuestPadIdE", c"guest pad states: none (no guest)", no_states(Ptr, i32, Arg) -> i32),
    service!(c"_ZN2nn10streamplay17GetGuestPadStatesEPNS0_13GuestPadStateINS_3hid16NpadJoyDualStateEEEiRKNS0_10GuestPadIdE", c"guest pad states: none (no guest)", no_states(Ptr, i32, Arg) -> i32),
    service!(c"_ZN2nn10streamplay17GetGuestPadStatesEPNS0_13GuestPadStateINS_3hid17NpadJoyRightStateEEEiRKNS0_10GuestPadIdE", c"guest pad states: none (no guest)", no_states(Ptr, i32, Arg) -> i32),
    service!(c"_ZN2nn10streamplay17GetGuestPadStatesEPNS0_13GuestPadStateINS_3hid16NpadJoyLeftStateEEEiRKNS0_10GuestPadIdE", c"guest pad states: none (no guest)", no_states(Ptr, i32, Arg) -> i32),
    service!(c"_ZN2nn10streamplay28GetGuestSixAxisSensorHandlesEPNS0_24GuestSixAxisSensorHandleEiRKNS0_10GuestPadIdENS_4util10BitFlagSetILi32ENS_3hid12NpadStyleTagEEE", c"guest six-axis sensors: none (no guest)", no_handles(Ptr, i32, Arg, u32) -> i32),
    service!(c"_ZN2nn10streamplay27GetGuestSixAxisSensorStatesEPNS0_23GuestSixAxisSensorStateEiRKNS0_24GuestSixAxisSensorHandleE", c"guest six-axis states: none (no guest)", no_states(Ptr, i32, Arg) -> i32),
    service!(c"_ZN2nn10streamplay30GetGuestVibrationDeviceHandlesEPNS0_26GuestVibrationDeviceHandleEiRKNS0_10GuestPadIdENS_4util10BitFlagSetILi32ENS_3hid12NpadStyleTagEEE", c"guest vibration devices: none (no guest)", no_handles(Ptr, i32, Arg, u32) -> i32),
    service!(c"_ZN2nn10streamplay27GetGuestVibrationDeviceInfoEPNS_3hid19VibrationDeviceInfoERKNS0_26GuestVibrationDeviceHandleE", c"guest vibration device info: none (no guest)", vibration_info(*mut u64, Arg)),
    service!(c"_ZN2nn10streamplay18GetGuestJcmsHandleERKNS0_10GuestPadIdERKNS_3hid8JcmsTypeE", c"guest Joy-Con mouse handle: none (no guest)", mouse_handle(Arg, Arg) -> u32),
    service!(c"_ZN2nn10streamplay18GetGuestJcmsStatesEPNS0_14GuestJcmsStateEiRKNS0_15GuestJcmsHandleE", c"guest Joy-Con mouse states: none (no guest)", no_states(Ptr, i32, Arg) -> i32),
    // GameChat
    service!(c"_ZN2nn4chat10InitializeEv", c"GameChat (chat:u): ready, no chat", noop()),
    service!(c"_ZN2nn4chat10IsChattingEv", c"GameChat: not chatting", zero() -> u32),
    service!(c"_ZN2nn4chat20SetScreenSharingModeENS0_17ScreenSharingModeE", c"GameChat screen sharing mode: no chat to share with", ignore_mode(i32)),
    service!(c"_ZN2nn4chat28AttachToRoomInfoChangedEventEPNS_2os11SystemEventE", c"GameChat room info event: bound, never signaled (no chat room)", quiet_event(Ptr) -> u32),
    service!(c"_ZN2nn4chat35CalculateLocalCameraVideoBufferSizeEiii", c"GameChat local camera storage: a page (the host keeps the images)", video_size(i32, i32, i32) -> usize),
    service!(c"_ZN2nn4chat36CalculateRemoteCameraVideoBufferSizeEiii", c"GameChat remote camera storage: a page (the host keeps the images)", video_size(i32, i32, i32) -> usize),
    service!(c"_ZN2nn4chat33InitializeLocalCameraVideoStorageEPNS0_20LocalCameraVideoTypeEiiiPvm", c"GameChat local camera storage: blank native images (no camera)", video_init(Ptr, i32, i32, i32, Ptr, usize)),
    service!(c"_ZN2nn4chat34InitializeRemoteCameraVideoStorageEPNS0_21RemoteCameraVideoTypeEiiiPvm", c"GameChat remote camera storage: blank native images (no chat members)", video_init(Ptr, i32, i32, i32, Ptr, usize)),
    service!(c"_ZN2nn4chat31FinalizeLocalCameraVideoStorageEPNS0_20LocalCameraVideoTypeE", c"GameChat local camera storage: its images released", video_fini(Ptr)),
    service!(c"_ZN2nn4chat32FinalizeRemoteCameraVideoStorageEPNS0_21RemoteCameraVideoTypeE", c"GameChat remote camera storage: its images released", video_fini(Ptr)),
    service!(c"_ZN2nn4chat25GetLocalCameraImageHandleEPKNS0_20LocalCameraVideoTypeEi", c"GameChat local camera image: its blank native image", video_image(Arg, i32) -> u32),
    service!(c"_ZN2nn4chat26GetRemoteCameraImageHandleEPKNS0_21RemoteCameraVideoTypeEi", c"GameChat remote camera image: its blank native image", video_image(Arg, i32) -> u32),
    service!(c"_ZN2nn4chat14GetChattingUidEv", c"GameChat: the chatting user; nobody (a zero Uid)", chatting_uid() -> Uid),
    service!(c"_ZN2nn4chat11GetRoomInfoEPNS0_8RoomInfoE", c"GameChat room: none (fails, the structure is left as it was)", room_info(Ptr) -> u32),
    service!(c"_ZN2nn4chat13SetSharingKeyERKNS0_10SharingKeyE", c"GameChat sharing key: kept nowhere (no chat)", success_arg(Arg) -> u32),
    service!(c"_ZN2nn4chat15ClearSharingKeyEv", c"GameChat sharing key cleared (no chat)", noop()),
    service!(c"_ZN2nn4chat13ShowChatStartERKNS_7account3UidE", c"GameChat start applet: not shown (no chat)", success_arg(Arg) -> u32),
    service!(c"_ZN2nn4chat22ShowCameraSharingGuideEv", c"GameChat camera sharing guide: not shown", success() -> u32),
    service!(c"_ZN2nn4chat28ShowLocalCameraConfigurationENS0_25CameraImageProcessingModeE", c"GameChat camera configuration applet: not shown", success_mode(i32) -> u32),
    service!(c"_ZN2nn4chat44GetCameraImageProcessingModeForVirtualCameraEv", c"GameChat camera image processing mode: the default", camera_mode() -> i32),
    service!(c"_ZN2nn4chat50AttachToLocalCameraImageProcessingModeChangedEventEPNS_2os11SystemEventE", c"GameChat local camera mode event: bound, never signaled (no camera)", quiet_event(Ptr) -> u32),
    service!(c"_ZN2nn4chat33GetLocalCameraImageProcessingModeEPNS0_25CameraImageProcessingModeE", c"GameChat local camera image processing mode: the default", local_mode(*mut u8) -> u32),
    service!(c"_ZN2nn4chat22GetRealtimeAudioLevelsEPNS0_10AudioLevelEiPKNS_7account23NetworkServiceAccountIdEi", c"GameChat members' audio levels: no members, none written", audio_levels(Ptr, i32, Arg, i32) -> i32),
    service!(c"_ZN2nn4chat23InitializeVirtualCameraEPNS0_17VirtualCameraTypeE", c"GameChat virtual camera: nothing to show it to", success_object(Ptr) -> u32),
    service!(c"_ZN2nn4chat21FinalizeVirtualCameraEPNS0_17VirtualCameraTypeE", c"GameChat virtual camera finalized", ignore(Ptr)),
    service!(c"_ZN2nn4chat19EnableVirtualCameraEPNS0_17VirtualCameraTypeE", c"GameChat virtual camera enabled: nothing to show it to", success_object(Ptr) -> u32),
    service!(c"_ZN2nn4chat20DisableVirtualCameraEPNS0_17VirtualCameraTypeE", c"GameChat virtual camera disabled", success_object(Ptr) -> u32),
    service!(c"_ZN2nn4chat43SetVirtualCameraContainPhotographedContentsEPNS0_17VirtualCameraTypeEb", c"GameChat virtual camera flag: kept nowhere", photo(Ptr, u32)),
    service!(c"_ZN2nn4chat34GetVirtualCameraNativeWindowHandleEPKNS0_17VirtualCameraTypeE", c"GameChat virtual camera window: an off-screen one (nobody receives it)", camera_window(Arg) -> u64),
    service!(c"_ZN2nn4chat25StartLocalCameraStreamingEv", c"GameChat local camera streaming: no camera, nothing streams", success() -> u32),
    service!(c"_ZN2nn4chat24StopLocalCameraStreamingEv", c"GameChat local camera streaming stopped", success() -> u32),
    service!(c"_ZN2nn4chat26StartRemoteCameraStreamingERKNS_7account23NetworkServiceAccountIdE", c"GameChat remote camera streaming: no members", success_arg(Arg) -> u32),
    service!(c"_ZN2nn4chat25StopRemoteCameraStreamingERKNS_7account23NetworkServiceAccountIdE", c"GameChat remote camera streaming stopped", success_arg(Arg) -> u32),
    service!(c"_ZN2nn4chat27RequestNextLocalCameraImageEPNS_2gs16NativeSyncHandleEPNS0_20LocalCameraVideoTypeEiS2_", c"GameChat next local camera image: none comes (fails)", next_local(Ptr, Ptr, i32, Ptr) -> u32),
    service!(c"_ZN2nn4chat28RequestNextRemoteCameraImageEPNS_2gs16NativeSyncHandleEPNS0_21RemoteCameraVideoTypeEiS2_RKNS_7account23NetworkServiceAccountIdE", c"GameChat next remote camera image: none comes (fails)", next_remote(Ptr, Ptr, i32, Ptr, Arg) -> u32),
    service!(c"_ZN2nn4chat46BeginFullScreenWithLocalCameraAvailableSectionEb", c"GameChat full-screen section begun: no chat to tell", success_flag(u32) -> u32),
    service!(c"_ZN2nn4chat44EndFullScreenWithLocalCameraAvailableSectionEv", c"GameChat full-screen section ended", noop()),
    service!(c"_ZN2nn4chat48AttachToLocalCameraZoomMagnificationChangedEventEPNS_2os11SystemEventE", c"GameChat local camera zoom event: bound, never signaled (no camera)", quiet_event(Ptr) -> u32),
    service!(c"_ZN2nn4chat31GetLocalCameraZoomMagnificationEv", c"GameChat local camera zoom: what the game last set (1.0 at start)", zoom() -> f32),
    service!(c"_ZN2nn4chat31SetLocalCameraZoomMagnificationEf", c"GameChat local camera zoom: kept for the getter (no camera)", set_zoom(f32) -> u32),
    service!(c"_ZN2nn4chat21ShowCameraPlaySupportENS0_25CameraImageProcessingModeEb", c"GameChat camera play support applet: not shown", show_play(i32, u32) -> u32),
    service!(c"_ZN2nn4chat15ReadAudioStreamEPmPvmRKNS_7account23NetworkServiceAccountIdE", c"GameChat member audio stream: no members, nothing read", read_audio(*mut usize, Ptr, usize, Arg) -> u32),
    service!(c"_ZN2nn4chat24StopAudioStreamRecordingERKNS_7account23NetworkServiceAccountIdE", c"GameChat member audio recording stopped (no members)", ignore_arg(Arg)),
    service!(c"_ZN2nn4chat28DestroyAudioStreamWorkBufferEv", c"GameChat audio stream work buffer: none to release", noop()),
];
