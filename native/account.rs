// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Process-local account sessions and the native user selector. The durable
//! registry lives in account_users. Only explicit creation changes that registry.
use crate::{
    account_users::{
        SLOTS, UID_BASE, UID_NAMESPACE, dm_account_create_user, dm_account_nickname,
        dm_account_preselected_user, dm_account_user, dm_account_users, dm_account_users_teardown,
    },
    force::{Entry, service},
};
use std::{
    collections::HashMap,
    env,
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{LazyLock, Mutex, MutexGuard},
};

type Uid = [u64; 2];
type Handle = [u64; 3];
type Ptr = *mut c_void;
const OK: u32 = 0;
const FAIL: u32 = 0x2a2;
const CANCELED: u32 = 124 | 1 << 9;
const CREATE: i32 = -2;
const SKIP: i32 = -3;

#[derive(Clone, Copy)]
#[repr(C)]
struct Choice {
    slot: i32,
    open: i32,
    nickname: [c_char; 33],
}
const _: () = {
    assert!(size_of::<Uid>() == 16 && size_of::<Handle>() == 24);
    assert!(size_of::<Choice>() == 44 && align_of::<Choice>() == 4);
    assert!(SLOTS == 8);
};

unsafe extern "C" {
    fn dm_applet_enter(name: *const c_char);
    fn dm_applet_leave();
    fn dm_thread_native_wait(entering: i32);
    fn dm_input_hold(hold: i32);
    fn dm_log(format: *const c_char, ...);
    fn front_metal_layer() -> Ptr;
    fn front_user_select(users: *const Choice, count: i32, create: i32, skip: i32) -> i32;
    fn hle_signal_system_event(event: Ptr);
    fn getenv(name: *const c_char) -> *mut c_char;
}

fn uid(slot: usize) -> Uid {
    [UID_BASE + slot as u64, UID_NAMESPACE]
}

// Decode identities without consulting the registry. Exclusions can apply to
// unused slots and a handle can outlive its original user's registration.
fn slot_of([low, high]: Uid) -> Option<usize> {
    let slot = low.wrapping_sub(UID_BASE) as usize;
    (high == UID_NAMESPACE && slot < SLOTS).then_some(slot)
}

struct Sessions {
    by_token: HashMap<u64, usize>,
    opens: [usize; SLOTS],
    token: u64,
    last: Option<usize>,
    pushed: u32,
    popped: bool,
}

impl Sessions {
    fn new() -> Self {
        Self {
            by_token: HashMap::new(),
            opens: [0; SLOTS],
            token: 0x5553_4552_0000_0000,
            last: None,
            pushed: 0,
            popped: false,
        }
    }

    fn opened(&self) -> u32 {
        self.opens
            .iter()
            .enumerate()
            .fold(0, |mask, (slot, &n)| mask | (u32::from(n != 0) << slot))
    }
}

fn sessions() -> MutexGuard<'static, Sessions> {
    static STATE: LazyLock<Mutex<Sessions>> = LazyLock::new(|| Mutex::new(Sessions::new()));
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

#[unsafe(no_mangle)]
extern "C" fn dm_account_teardown() {
    dm_account_users_teardown();
    *sessions() = Sessions::new();
}

#[unsafe(no_mangle)]
extern "C" fn dm_account_pushed_users() -> u32 {
    sessions().pushed
}

extern "C" fn initialize() {
    dm_account_users();
}

// All guest data goes through raw pointers. The ABI supplies the indicated
// byte spans, but buffers may be unaligned and inputs can overlap outputs.
unsafe extern "C" fn open_user(out: *mut Handle, id: *const Uid) -> u32 {
    let slot = unsafe { dm_account_user(id.cast()) } as usize;
    if slot >= SLOTS || out.is_null() {
        return FAIL;
    }
    let mut state = sessions();
    if state.by_token.try_reserve(1).is_err() {
        return FAIL;
    }
    let Some(token) = state.token.checked_add(1) else {
        return FAIL;
    };
    state.token = token;
    state.by_token.insert(token, slot);
    state.opens[slot] += 1;
    state.last = Some(slot);
    let [a, b] = uid(slot);
    unsafe { out.write_unaligned([a, b, token]) };
    OK
}

unsafe extern "C" fn open_preselected(out: *mut Handle) -> u32 {
    unsafe { open_user(out, &uid(dm_account_preselected_user() as usize)) }
}

unsafe extern "C" fn try_open(out: *mut Handle) -> u32 {
    u32::from(unsafe { open_preselected(out) } == OK)
}

unsafe extern "C" fn close_user(handle: *const Handle) {
    if handle.is_null() {
        return;
    }
    let [a, b, token] = unsafe { handle.read_unaligned() };
    let Some(slot) = slot_of([a, b]) else { return };
    let mut state = sessions();
    // A copied handle can close its token only once. Neither a stale token
    // nor a real token paired with a different UID closes another session.
    if state.by_token.get(&token) == Some(&slot) {
        state.by_token.remove(&token);
        state.opens[slot] -= 1;
    }
}

unsafe extern "C" fn get_user_id(out: *mut Uid, handle: *const Handle) -> u32 {
    if out.is_null() || handle.is_null() {
        return FAIL;
    }
    // Guest-constructed handles need only supply their first two words.
    unsafe { ptr::copy(handle.cast::<u8>(), out.cast(), size_of::<Uid>()) };
    OK
}

unsafe extern "C" fn last_opened(out: *mut Uid) -> u32 {
    if out.is_null() {
        return FAIL;
    }
    let last = sessions().last;
    let slot = last.unwrap_or_else(|| dm_account_preselected_user() as usize);
    unsafe { out.write_unaligned(uid(slot)) };
    OK
}

unsafe extern "C" fn nickname(out: *mut c_char, id: *const Uid) -> u32 {
    let slot = unsafe { dm_account_user(id.cast()) };
    if slot < 0 || out.is_null() {
        return FAIL;
    }
    unsafe { dm_account_nickname(slot, out, 33) };
    OK
}

unsafe extern "C" fn exists(out: *mut u8, id: *const Uid) -> u32 {
    if out.is_null() {
        return FAIL;
    }
    unsafe { out.write(u8::from(dm_account_user(id.cast()) >= 0)) };
    OK
}

unsafe extern "C" fn user_count(out: *mut i32) -> u32 {
    if out.is_null() {
        return FAIL;
    }
    let users = dm_account_users();
    unsafe { out.write_unaligned(users.count_ones() as i32) };
    if users == 0 { FAIL } else { OK }
}

fn slots(mask: u32) -> impl Iterator<Item = usize> {
    (0..SLOTS).filter(move |&slot| mask & (1 << slot) != 0)
}

unsafe fn list(count: *mut i32, out: *mut Uid, max: i32, mask: u32) {
    let mut n = 0;
    if !out.is_null() {
        for slot in slots(mask).take(max.max(0) as usize) {
            unsafe { out.add(n).write_unaligned(uid(slot)) };
            n += 1;
        }
    }
    if !count.is_null() {
        unsafe { count.write_unaligned(n as i32) };
    }
}

unsafe extern "C" fn list_open(count: *mut i32, out: *mut Uid, max: i32) -> u32 {
    let opened = sessions().opened();
    unsafe { list(count, out, max, opened) };
    OK
}

unsafe extern "C" fn list_all(count: *mut i32, out: *mut Uid, max: i32) -> u32 {
    let users = dm_account_users();
    unsafe { list(count, out, max, users) };
    if users == 0 { FAIL } else { OK }
}

extern "C" fn push_open() {
    let mut state = sessions();
    state.pushed = state.opened();
}

/// # Safety
/// A non-null value must be a NUL-terminated environment string.
pub(crate) unsafe fn parse_open_users(value: *const c_char) -> u32 {
    if value.is_null() {
        return 0;
    }
    let mut mask = 0u32;
    for &byte in unsafe { CStr::from_ptr(value) }.to_bytes() {
        let Some(digit) = (byte as char).to_digit(16) else {
            return 0;
        };
        mask = (mask << 4) | digit;
        if mask >= 1 << SLOTS {
            return 0;
        }
    }
    mask
}

unsafe extern "C" fn pop_open(count: *mut i32, out: *mut Handle, max: i32) {
    // Claim the one-shot handoff before opening each slot with a fresh token.
    let mask = {
        let mut state = sessions();
        if state.popped {
            0
        } else {
            state.popped = true;
            unsafe { parse_open_users(getenv(c"DM_OPEN_USERS".as_ptr())) }
        }
    };
    let mut n = 0;
    if !out.is_null() {
        for slot in slots(mask) {
            if n >= max {
                break;
            }
            if unsafe { open_user(out.add(n as usize), &uid(slot)) } == OK {
                n += 1;
            }
        }
    }
    if !count.is_null() {
        unsafe { count.write_unaligned(n) };
    }
}

fn auto_choice(eligible: u32, opened: u32) -> i32 {
    if eligible == 0 {
        return -1;
    }
    let pre = dm_account_preselected_user();
    // Prefer an unopened slot. Within either group the launch user wins.
    for mask in [eligible & !opened, eligible] {
        if mask != 0 {
            return if mask & (1 << pre) != 0 {
                pre
            } else {
                mask.trailing_zeros() as i32
            };
        }
    }
    -1
}

fn picker(eligible: u32, opened: u32, create: bool, skip: bool) -> i32 {
    let mut choices = [Choice {
        slot: 0,
        open: 0,
        nickname: [0; 33],
    }; SLOTS];
    for (choice, slot) in choices.iter_mut().zip(slots(eligible)) {
        choice.slot = slot as i32;
        choice.open = i32::from(opened & (1 << slot) != 0);
        unsafe { dm_account_nickname(choice.slot, choice.nickname.as_mut_ptr(), 33) };
    }
    // The synchronous native picker owns controller input until it returns.
    unsafe {
        dm_input_hold(1);
        let choice = front_user_select(
            choices.as_ptr(),
            eligible.count_ones() as i32,
            i32::from(create),
            i32::from(skip),
        );
        dm_input_hold(0);
        choice
    }
}

unsafe fn select_user(out: *mut Uid, settings: *const u8, creator: bool) -> u32 {
    let users = dm_account_users();
    if users == 0 || out.is_null() {
        return FAIL;
    }
    let mut excluded = 0;
    // UserSelectionSettings contains eight potentially unaligned excluded IDs
    // and five independent flags at offsets 0x80..=0x84.
    if !settings.is_null() {
        for i in 0..SLOTS {
            let id = unsafe { settings.cast::<Uid>().add(i).read_unaligned() };
            if let Some(slot) = slot_of(id) {
                excluded |= 1 << slot;
            }
        }
    }
    let flag = |offset| !settings.is_null() && unsafe { settings.add(offset).read() } != 0;
    let network = flag(0x81);
    if network && !flag(0x84) {
        return FAIL;
    }
    if !creator && flag(0x80) && !flag(0x83) && excluded == 0 && users.is_power_of_two() && !network
    {
        unsafe { out.write_unaligned(uid(0)) };
        return OK;
    }
    let eligible = if creator { 0 } else { users & !excluded };
    let fresh = slots(!(users | excluded) & !1).next();
    let skip = flag(0x82);
    if eligible == 0 && fresh.is_none() && !skip {
        return CANCELED;
    }
    let opened = sessions().opened();
    let auto = unsafe { front_metal_layer() }.is_null()
        || ["DM_KEYS", "DM_CTL"]
            .iter()
            .any(|key| env::var_os(key).is_some_and(|v| !v.is_empty()));
    let choice = if auto {
        auto_choice(eligible, opened)
    } else {
        picker(eligible, opened, fresh.is_some(), skip)
    };
    let slot = match choice {
        SKIP if skip => {
            unsafe { out.write_unaligned([0; 2]) };
            return OK;
        }
        CREATE => {
            let Some(slot) = fresh else { return CANCELED };
            if dm_account_create_user(slot as i32) != 0 {
                return FAIL;
            }
            slot
        }
        i if (i as usize) < SLOTS && eligible & (1 << i) != 0 => i as usize,
        _ => return CANCELED,
    };
    unsafe {
        out.write_unaligned(uid(slot));
        dm_log(
            c"[dm] account user selector: user %d selected%s".as_ptr(),
            (slot + 1) as i32,
            (if auto { c" (auto)" } else { c"" }).as_ptr(),
        );
    }
    OK
}

unsafe fn applet(out: *mut Uid, settings: *const u8, creator: bool) -> u32 {
    static SELECTORS: Mutex<()> = Mutex::new(());
    let name = if creator {
        c"user creator"
    } else {
        c"user selector"
    };
    // Release the guest core before waiting. Other threads remain free to
    // open or close accounts while the player chooses a profile.
    unsafe {
        dm_applet_enter(name.as_ptr());
        dm_thread_native_wait(1);
    }
    let result = {
        let _selector = SELECTORS.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { select_user(out, settings, creator) }
    };
    unsafe {
        dm_thread_native_wait(0);
        dm_applet_leave();
    }
    result
}

unsafe extern "C" fn show_selector(out: *mut Uid, settings: *const u8) -> u32 {
    unsafe { applet(out, settings, false) }
}

extern "C" fn show_creator() -> u32 {
    unsafe { applet(&mut [0; 2], ptr::null(), true) }
}

// The SDK constructs and manages polymorphic AsyncContext objects itself.
// There is no online session. Its event signals immediately and reading the
// result fails, while a required network account returns applet cancellation.
extern "C" fn ensure_network(_: *const Handle) -> u32 {
    CANCELED
}
extern "C" fn fail_handle(_: *const Handle) -> u32 {
    FAIL
}
extern "C" fn fail_request(_: Ptr, _: *const Handle) -> u32 {
    FAIL
}
extern "C" fn fail_cached(_: Ptr, _: *const Handle, _: Ptr, _: u64) -> u32 {
    FAIL
}
extern "C" fn fail_create(_: Ptr, _: *const Handle, _: *const c_void, _: Ptr, _: u64) -> u32 {
    FAIL
}
extern "C" fn fail_result(_: Ptr) -> u32 {
    FAIL
}
extern "C" fn cancel(_: Ptr) -> u32 {
    OK
}
extern "C" fn empty(_: Ptr) {}
extern "C" fn move_context(this: Ptr, _: Ptr) -> Ptr {
    this
}

unsafe extern "C" fn event(_: Ptr, ev: Ptr) -> u32 {
    unsafe { hle_signal_system_event(ev) };
    OK
}

unsafe extern "C" fn done(_: Ptr, out: *mut u8) -> u32 {
    if !out.is_null() {
        unsafe { out.write(1) };
    }
    OK
}

unsafe extern "C" fn unavailable(out: *mut u8, _: *const Handle) -> u32 {
    if !out.is_null() {
        unsafe { out.write(0) };
    }
    OK
}

unsafe extern "C" fn load_token(n: *mut u64, _: *mut c_char, _: u64, _: *const Handle) -> u32 {
    if !n.is_null() {
        unsafe { n.write_unaligned(0) };
    }
    FAIL
}

unsafe extern "C" fn read_auth(_: Ptr, n: *mut u64, _: *mut c_char, _: u64) -> u32 {
    if !n.is_null() {
        unsafe { n.write_unaligned(0) };
    }
    FAIL
}

// Host save management has no thumbnail store.
extern "C" fn store_thumb(_: *const Uid, _: *const c_void, _: u64) -> u32 {
    OK
}
extern "C" fn delete_thumb(_: *const Uid) -> u32 {
    OK
}

unsafe extern "C" fn load_image(n: *mut u64, buf: Ptr, capacity: u64, _: *const Uid) -> u32 {
    if !buf.is_null() {
        let len = PROFILE_IMAGE.len().min(capacity as usize);
        unsafe {
            buf.cast::<u8>()
                .copy_from_nonoverlapping(PROFILE_IMAGE.as_ptr(), len)
        };
    }
    if !n.is_null() {
        unsafe { n.write_unaligned(PROFILE_IMAGE.len() as u64) };
    }
    OK
}

// Pinned host's plain 256x256 baseline JPEG. The entropy-coded body is
// zero-filled between its first block and the final padding / EOI marker.
const PROFILE_IMAGE: [u8; 670] = {
    let header = [
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06,
        0x05, 0x08, 0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0a, 0x0c, 0x14, 0x0d, 0x0c, 0x0b, 0x0b,
        0x0c, 0x19, 0x12, 0x13, 0x0f, 0x14, 0x1d, 0x1a, 0x1f, 0x1e, 0x1d, 0x1a, 0x1c, 0x1c, 0x20,
        0x24, 0x2e, 0x27, 0x20, 0x22, 0x2c, 0x23, 0x1c, 0x1c, 0x28, 0x37, 0x29, 0x2c, 0x30, 0x31,
        0x34, 0x34, 0x34, 0x1f, 0x27, 0x39, 0x3d, 0x38, 0x32, 0x3c, 0x2e, 0x33, 0x34, 0x32, 0xff,
        0xdb, 0x00, 0x43, 0x01, 0x09, 0x09, 0x09, 0x0c, 0x0b, 0x0c, 0x18, 0x0d, 0x0d, 0x18, 0x32,
        0x21, 0x1c, 0x21, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
        0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
        0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
        0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x01, 0x00,
        0x01, 0x00, 0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xff, 0xc4, 0x00,
        0x15, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x05, 0xff, 0xc4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xc4, 0x00,
        0x15, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x05, 0xff, 0xc4, 0x00, 0x14, 0x11, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xda, 0x00,
        0x0c, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3f, 0x00, 0x8e, 0x02, 0xe2, 0x50,
    ];
    let mut image = [0u8; 670];
    let mut i = 0;
    while i < header.len() {
        image[i] = header[i];
        i += 1;
    }
    image[667] = 0x3f;
    image[668] = 0xff;
    image[669] = 0xd9;
    image
};

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_account_services: [Entry; 41] = [
    service!(c"_ZN2nn7account10InitializeEv", c"connects to the local account service", initialize()),
    service!(c"_ZN2nn7account13ListOpenUsersEPiPNS0_3UidEi", c"only users with a live account session", list_open(*mut i32, *mut Uid, i32) -> u32),
    service!(c"_ZN2nn7account12ListAllUsersEPiPNS0_3UidEi", c"registered local users, including closed users", list_all(*mut i32, *mut Uid, i32) -> u32),
    service!(c"_ZN2nn7account16ShowUserSelectorEPNS0_3UidERKNS0_21UserSelectionSettingsE", c"native user choice, respecting excluded UIDs and skip settings", show_selector(*mut Uid, *const u8) -> u32),
    service!(c"_ZN2nn7account12PopOpenUsersEPiPNS0_10UserHandleEi", c"consume users handed over by the previous program", pop_open(*mut i32, *mut Handle, i32)),
    service!(c"_ZN2nn7account13PushOpenUsersEv", c"snapshot current open users for the next program", push_open()),
    service!(c"_ZN2nn7account22TryOpenPreselectedUserEPNS0_10UserHandleE", c"open a session for the launch user (returns bool)", try_open(*mut Handle) -> u32),
    service!(c"_ZN2nn7account19OpenPreselectedUserEPNS0_10UserHandleE", c"open a session for the launch user", open_preselected(*mut Handle) -> u32),
    service!(c"_ZN2nn7account17GetLastOpenedUserEPNS0_3UidE", c"the most recently opened user (the launch user initially)", last_opened(*mut Uid) -> u32),
    service!(c"_ZN2nn7account8OpenUserEPNS0_10UserHandleERKNS0_3UidE", c"open a session for a registered local user", open_user(*mut Handle, *const Uid) -> u32),
    service!(c"_ZN2nn7account9GetUserIdEPNS0_3UidERKNS0_10UserHandleE", c"gets the Uid from any handle, as the SDK accessor does", get_user_id(*mut Uid, *const Handle) -> u32),
    service!(c"_ZN2nn7account11GetNicknameEPNS0_8NicknameERKNS0_3UidE", c"stored nickname or Player / Player N (DM_NICK overrides user 1)", nickname(*mut c_char, *const Uid) -> u32),
    service!(c"_ZN2nn7account36EnsureNetworkServiceAccountAvailableERKNS0_10UserHandleE", c"offline network account check returns applet cancellation", ensure_network(*const Handle) -> u32),
    service!(c"_ZN2nn7account26GetNetworkServiceAccountIdEPNS0_23NetworkServiceAccountIdERKNS0_10UserHandleE", c"network service account, out of scope; cut", fail_request(Ptr, *const Handle) -> u32),
    service!(c"_ZN2nn7account37LoadNetworkServiceAccountIdTokenCacheEPmPcmRKNS0_10UserHandleE", c"network service account token, out of scope; cut", load_token(*mut u64, *mut c_char, u64, *const Handle) -> u32),
    service!(c"_ZN2nn7account40ShowLicenseRequirementsForNetworkServiceERKNS0_10UserHandleE", c"online membership notice applet, out of scope; cut", fail_handle(*const Handle) -> u32),
    service!(c"_ZN2nn7account29LoadCachedNintendoAccountInfoEPNS0_25CachedNintendoAccountInfoERKNS0_10UserHandleEPvm", c"cached Nintendo Account info: none linked, fails", fail_cached(Ptr, *const Handle, Ptr, u64) -> u32),
    service!(c"_ZN2nn7account44EnsureNetworkServiceAccountIdTokenCacheAsyncEPNS0_12AsyncContextERKNS0_10UserHandleE", c"network service account token, out of scope; cut", fail_request(Ptr, *const Handle) -> u32),
    service!(c"_ZN2nn7account12AsyncContext14GetSystemEventEPNS_2os11SystemEventE", c"async completion event; fires immediately", event(Ptr, Ptr) -> u32),
    service!(c"_ZN2nn7account12AsyncContext9GetResultEv", c"async result; networking is cut, always fails", fail_result(Ptr) -> u32),
    service!(c"_ZN2nn7account42NintendoAccountAuthorizationRequestContextC1Ev", c"Nintendo Account authorization, out of scope; the constructor writes no memory", empty(Ptr)),
    service!(c"_ZN2nn7account42NintendoAccountAuthorizationRequestContextD1Ev", c"Nintendo Account authorization, out of scope", empty(Ptr)),
    service!(c"_ZN2nn7account41CreateNintendoAccountAuthorizationRequestEPNS0_42NintendoAccountAuthorizationRequestContextERKNS0_10UserHandleERKNS0_45NintendoAccountAuthorizationRequestParametersEPvm", c"Nintendo Account authorization, out of scope; cut", fail_create(Ptr, *const Handle, *const c_void, Ptr, u64) -> u32),
    service!(c"_ZN2nn7account42NintendoAccountAuthorizationRequestContext14GetSystemEventEPNS_2os11SystemEventE", c"authorization completion event; fires immediately", event(Ptr, Ptr) -> u32),
    service!(c"_ZN2nn7account42NintendoAccountAuthorizationRequestContext34GetResultWithInteractionIfRequiredEv", c"authorization result; always fails", fail_result(Ptr) -> u32),
    service!(c"_ZN2nn7account42NintendoAccountAuthorizationRequestContext10GetIdTokenEPmPcm", c"authorization token; always fails", read_auth(Ptr, *mut u64, *mut c_char, u64) -> u32),
    service!(c"_ZN2nn7account42NintendoAccountAuthorizationRequestContext20GetAuthorizationCodeEPmPcm", c"authorization code; always fails", read_auth(Ptr, *mut u64, *mut c_char, u64) -> u32),
    service!(c"_ZN2nn7account42NintendoAccountAuthorizationRequestContext8GetStateEPmPcm", c"authorization state string; always fails", read_auth(Ptr, *mut u64, *mut c_char, u64) -> u32),
    service!(c"_ZN2nn7account12GetUserCountEPi", c"number of registered local users", user_count(*mut i32) -> u32),
    service!(c"_ZN2nn7account18ListQualifiedUsersEPiPNS0_3UidEi", c"local users qualified for offline play", list_all(*mut i32, *mut Uid, i32) -> u32),
    service!(c"_ZN2nn7account16GetUserExistenceEPbRKNS0_3UidE", c"whether the UID is registered", exists(*mut u8, *const Uid) -> u32),
    service!(c"_ZN2nn7account15ShowUserCreatorEv", c"native user creation, persisted before returning", show_creator() -> u32),
    service!(c"_ZN2nn7account16LoadProfileImageEPmPvmRKNS0_3UidE", c"user profile image: the local user's, a plain 256x256 JPEG", load_image(*mut u64, Ptr, u64, *const Uid) -> u32),
    service!(c"_ZN2nn7account27StoreSaveDataThumbnailImageERKNS0_3UidEPKvm", c"save-data thumbnail for the system's data management screen; the host keeps none", store_thumb(*const Uid, *const c_void, u64) -> u32),
    service!(c"_ZN2nn7account28DeleteSaveDataThumbnailImageERKNS0_3UidE", c"save-data thumbnail; the host keeps none", delete_thumb(*const Uid) -> u32),
    service!(c"_ZN2nn7account32IsNetworkServiceAccountAvailableEPbRKNS0_10UserHandleE", c"network service account, out of scope; always unavailable", unavailable(*mut u8, *const Handle) -> u32),
    service!(c"_ZN2nn7account9CloseUserERKNS0_10UserHandleE", c"close exactly this session; other opens remain live", close_user(*const Handle)),
    service!(c"_ZN2nn7account12AsyncContext6CancelEv", c"async context cancel; no request", cancel(Ptr) -> u32),
    service!(c"_ZN2nn7account12AsyncContext7HasDoneEPb", c"async context: always done", done(Ptr, *mut u8) -> u32),
    service!(c"_ZN2nn7account12AsyncContextD1Ev", c"async context destructor; no session to close", empty(Ptr)),
    service!(c"_ZN2nn7account12AsyncContextaSEOS1_", c"async context move assignment; the object holds no host state", move_context(Ptr, Ptr) -> Ptr),
];
