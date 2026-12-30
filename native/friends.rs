// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Local friends, notifications, presence and play-history responses. All
//! calls enter through the host stack switch. No request leaves this process.
use crate::force::{Entry, service};
use core::ffi::{c_char, c_void};
use std::sync::{Mutex, TryLockError};

type Ptr = *mut c_void;
type Arg = *const c_void;
const OK: u32 = 0;
const FAIL: u32 = 0x2a2;

unsafe extern "C" {
    fn dm_net_enabled() -> i32;
    fn dm_thread_native_wait(entering: i32);
    fn hle_bind_system_event(event: Ptr, autoclear: i32);
    fn hle_signal_system_event(event: Ptr);
    fn arc4random_buf(buf: Ptr, len: usize);
    fn arc4random() -> u32;
}

extern "C" fn initialize() {}
extern "C" fn no_session(_: Ptr) {}

unsafe extern "C" fn complete(_: Ptr, event: Ptr) -> u32 {
    // An asynchronous call completes immediately, even when its result is failure.
    unsafe { hle_signal_system_event(event) };
    OK
}

unsafe extern "C" fn empty(count: *mut i32, _: Ptr, _: i32, _: i32) -> u32 {
    if !count.is_null() {
        unsafe { count.write_unaligned(0) };
    }
    OK
}

unsafe extern "C" fn friend_list(count: *mut i32, out: Ptr, offset: i32, n: i32, _: Arg) -> u32 {
    unsafe { empty(count, out, offset, n) }
}

// Older callers without an explicit user get a successful empty list.
// The overload with a user still clears the count but returns failure.
unsafe extern "C" fn blocked(count: *mut i32, out: Ptr, _: Arg, offset: i32, n: i32) -> u32 {
    unsafe { empty(count, out, offset, n) };
    FAIL
}

unsafe extern "C" fn unavailable(out: *mut u8) -> u32 {
    if !out.is_null() {
        unsafe { out.write(0) };
    }
    OK
}

unsafe extern "C" fn unavailable_for(out: *mut u8, _: Arg) -> u32 {
    unsafe { unavailable(out) }
}

unsafe extern "C" fn empty_url(_: Arg, url: *mut c_char, _: i32) -> u32 {
    unsafe { unavailable(url.cast()) }
}

// The SDK's event constructor runs between the host's lookup and insertion.
// Serialize that interval for each stable guest event, including after a close.
// Only the SDK accesses the bytes. Never form Rust references to live events.
#[repr(C, align(16))]
struct Event([u8; 0x100]);

fn bind(lock: &Mutex<()>, event: *mut Event) -> Ptr {
    // Match dm_host_lock. The owner can run guest code, so a waiter must
    // release its guest core for a same-core priority handoff to complete.
    let _guard = match lock.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            unsafe { dm_thread_native_wait(1) };
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            unsafe { dm_thread_native_wait(0) };
            guard
        }
    };
    unsafe { hle_bind_system_event(event.cast(), 0) };
    event.cast()
}

extern "C" fn notification(_: Ptr) -> Ptr {
    static LOCK: Mutex<()> = Mutex::new(());
    static mut EVENT: Event = Event([0; 0x100]);
    bind(&LOCK, &raw mut EVENT)
}

extern "C" fn invitation() -> Ptr {
    static LOCK: Mutex<()> = Mutex::new(());
    static mut EVENT: Event = Event([0; 0x100]);
    bind(&LOCK, &raw mut EVENT)
}

extern "C" fn no_invitation(_: Ptr, _: *mut u64, _: Ptr, _: usize) -> i32 {
    0
}

extern "C" fn add_history(_: Arg, _: Arg, _: Arg) -> u32 {
    if unsafe { dm_net_enabled() } != 0 {
        OK
    } else {
        FAIL
    }
}

type Id = [u8; 16];

fn session_id(uid: Option<Id>) -> Id {
    // The no-user overload and overflow share slot zero. An explicit all-zero
    // Uid is distinct. Each of eight users keeps its random ID for this process.
    static USERS: Mutex<[Option<(Id, Id)>; 9]> = Mutex::new([None; 9]);
    let mut users = USERS.lock().unwrap_or_else(|e| e.into_inner());
    let slot = match uid {
        None => 0,
        Some(id) => users[1..]
            .iter()
            .position(|user| user.is_none_or(|(stored, _)| stored == id))
            .map_or(0, |index| index + 1),
    };
    users[slot]
        .get_or_insert_with(|| {
            let mut random = [0; 16];
            unsafe { arc4random_buf(random.as_mut_ptr().cast(), random.len()) };
            (uid.unwrap_or_default(), random)
        })
        .1
}

unsafe extern "C" fn history_key(out: Ptr, uid: Arg, local: i32) -> u32 {
    if unsafe { dm_net_enabled() } == 0 || out.is_null() {
        return FAIL;
    }
    // SAFETY: The SDK provides an optional 16-byte Uid and a 64-byte
    // PlayHistoryRegistrationKey. Read first to permit overlapping buffers.
    let uid = (!uid.is_null()).then(|| unsafe { uid.cast::<Id>().read_unaligned() });
    let id = session_id(uid);
    let mut record = [0u8; 64];
    record[0..2].copy_from_slice(&0x101u16.to_le_bytes());
    record[2] = unsafe { arc4random() } as u8 & 7;
    record[4] = u8::from(local as u8 != 0);
    record[16..32].copy_from_slice(&id);
    // Only a local session marker, so the authentication field stays blank.
    unsafe {
        out.cast::<u8>()
            .copy_from_nonoverlapping(record.as_ptr(), record.len())
    };
    OK
}

unsafe extern "C" fn anonymous_key(out: Ptr, local: i32) -> u32 {
    unsafe { history_key(out, core::ptr::null(), local) }
}

// Even constant Result replies need the specific ABI of each SDK overload.
macro_rules! reply {
    ($name:expr, $reason:expr, ($($arg:ty),*) => $value:expr $(,)?) => {{
        extern "C" fn respond($(_: $arg),*) -> u32 { $value }
        service!($name, $reason, respond($($arg),*) -> u32)
    }};
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_friends_services: [Entry; 51] = [
    // Asynchronous requests
    service!(
        c"_ZN2nn7friends10InitializeEv",
        c"connects to the friends service (cut)",
        initialize(),
    ),
    service!(
        c"_ZN2nn7friends12AsyncContextC1Ev",
        c"async context creates no session (cut)",
        no_session(Ptr),
    ),
    service!(
        c"_ZN2nn7friends12AsyncContextD1Ev",
        c"async context has no session to close (cut)",
        no_session(Ptr),
    ),
    service!(
        c"_ZN2nn7friends12AsyncContext14GetSystemEventEPNS_2os11SystemEventE",
        c"completion event fires immediately (cut)",
        complete(Ptr, Ptr) -> u32,
    ),
    reply!(
        c"_ZNK2nn7friends12AsyncContext9GetResultEv",
        c"async result always fails (cut)",
        (Arg) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends12AsyncContext6CancelEv",
        c"async context has nothing to cancel (cut)",
        (Ptr) => OK,
    ),
    // Lists, profiles and play history
    service!(
        c"_ZN2nn7friends13GetFriendListEPiPNS0_6FriendEiiRKNS0_12FriendFilterE",
        c"friend list is empty",
        friend_list(*mut i32, Ptr, i32, i32, Arg) -> u32,
    ),
    reply!(
        c"_ZN2nn7friends25EnsureFriendListAvailableEPNS0_12AsyncContextE",
        c"friend list (cut): the request fails at once",
        (Ptr) => FAIL,
    ),
    service!(
        c"_ZN2nn7friends27CheckFriendListAvailabilityEPb",
        c"friend list unavailable (cut)",
        unavailable(*mut u8) -> u32,
    ),
    service!(
        c"_ZN2nn7friends18GetBlockedUserListEPiPNS_7account23NetworkServiceAccountIdEii",
        c"blocked user list is empty (cut)",
        empty(*mut i32, Ptr, i32, i32) -> u32,
    ),
    reply!(
        c"_ZN2nn7friends30EnsureBlockedUserListAvailableEPNS0_12AsyncContextE",
        c"blocked user list (cut): the request fails at once",
        (Ptr) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends30EnsureBlockedUserListAvailableEPNS0_12AsyncContextERKNS_7account3UidE",
        c"blocked user list (cut): the request fails at once",
        (Ptr, Arg) => FAIL,
    ),
    service!(
        c"_ZN2nn7friends32CheckBlockedUserListAvailabilityEPb",
        c"blocked user list unavailable (cut)",
        unavailable(*mut u8) -> u32,
    ),
    service!(
        c"_ZN2nn7friends32CheckBlockedUserListAvailabilityEPbRKNS_7account3UidE",
        c"blocked user list unavailable (cut)",
        unavailable_for(*mut u8, Arg) -> u32,
    ),
    reply!(
        c"_ZN2nn7friends14GetProfileListEPNS0_12AsyncContextEPNS0_7ProfileERKNS_7account3UidEPKNS5_23NetworkServiceAccountIdEi",
        c"profile query fails (cut)",
        (Ptr, Ptr, Arg, Arg, i32) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends14GetProfileListEPNS0_12AsyncContextEPNS0_7ProfileEPKNS_7account23NetworkServiceAccountIdEi",
        c"profile query fails (cut)",
        (Ptr, Ptr, Arg, i32) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends16UpdateFriendInfoEPNS0_6FriendERKNS_7account3UidEPKNS3_23NetworkServiceAccountIdEi",
        c"friend info update fails (cut)",
        (Ptr, Arg, Arg, i32) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends16UpdateFriendInfoEPNS0_6FriendEPKNS_7account23NetworkServiceAccountIdEi",
        c"friend info update fails (cut)",
        (Ptr, Arg, i32) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends6Friend6UpdateEv",
        c"friend info update fails (cut)",
        (Ptr) => FAIL,
    ),
    service!(
        c"_ZNK2nn7friends7Profile18GetProfileImageUrlEPNS0_3UrlENS0_9ImageSizeE",
        c"profile image URL is empty offline",
        empty_url(Arg, *mut c_char, i32) -> u32,
    ),
    service!(
        c"_ZN2nn7friends14AddPlayHistoryERKNS0_26PlayHistoryRegistrationKeyERKNS0_15InAppScreenNameES6_",
        c"play history is not kept; accepted in network mode, else not registered (cut)",
        add_history(Arg, Arg, Arg) -> u32,
    ),
    service!(
        c"_ZN2nn7friends29GetPlayHistoryRegistrationKeyEPNS0_26PlayHistoryRegistrationKeyERKNS_7account3UidEb",
        c"play history key: built with blank HMAC in network mode, else unavailable (cut)",
        history_key(Ptr, Arg, i32) -> u32,
    ),
    service!(
        c"_ZN2nn7friends29GetPlayHistoryRegistrationKeyEPNS0_26PlayHistoryRegistrationKeyEb",
        c"play history key: built with blank HMAC in network mode, else unavailable (cut)",
        anonymous_key(Ptr, i32) -> u32,
    ),
    // Notification queue
    service!(
        c"_ZN2nn7friends17NotificationQueueC1Ev",
        c"notification queue creates no session (cut)",
        no_session(Ptr),
    ),
    service!(
        c"_ZN2nn7friends17NotificationQueueD1Ev",
        c"notification queue has no session to close (cut)",
        no_session(Ptr),
    ),
    reply!(
        c"_ZN2nn7friends17NotificationQueue10InitializeERKNS_7account3UidE",
        c"notification queue opens, stays empty (cut)",
        (Ptr, Arg) => OK,
    ),
    reply!(
        c"_ZN2nn7friends17NotificationQueue10InitializeEv",
        c"notification queue opens, stays empty (cut)",
        (Ptr) => OK,
    ),
    service!(
        c"_ZN2nn7friends17NotificationQueue8FinalizeEv",
        c"notification queue has no session to close (cut)",
        no_session(Ptr),
    ),
    service!(
        c"_ZN2nn7friends17NotificationQueue14GetSystemEventEv",
        c"notification event never fires (cut)",
        notification(Ptr) -> Ptr,
    ),
    reply!(
        c"_ZN2nn7friends17NotificationQueue3PopEPNS0_16NotificationInfoE",
        c"notification queue is always empty (cut)",
        (Ptr, Ptr) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends17NotificationQueue5ClearEv",
        c"notification queue is already empty (cut)",
        (Ptr) => OK,
    ),
    // Invitations and applets
    service!(
        c"_ZN2nn7friends36GetFriendInvitationNotificationEventEv",
        c"invitation notification event never fires (cut)",
        invitation() -> Ptr,
    ),
    service!(
        c"_ZN2nn7friends38TryPopFriendInvitationNotificationInfoEPNS_7account3UidEPmPvm",
        c"no invitations (cut)",
        no_invitation(Ptr, *mut u64, Ptr, usize) -> i32,
    ),
    reply!(
        c"_ZN2nn7friends21StartFriendInvitationERKNS_7account3UidEiRKNS0_35FriendInvitationGameModeDescriptionEPKvm",
        c"invitations unavailable (cut)",
        (Arg, i32, Arg, Arg, usize) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends28StartSendingFriendInvitationERKNS_7account3UidEPKNS1_23NetworkServiceAccountIdEiRKNS0_35FriendInvitationGameModeDescriptionEPKvm",
        c"invitations unavailable (cut)",
        (Arg, Arg, i32, Arg, Arg, usize) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends18ShowUserDetailInfoERKNS_7account3UidERKNS1_23NetworkServiceAccountIdERKNS0_15InAppScreenNameESA_",
        c"friend detail applet (cut)",
        (Arg, Arg, Arg, Arg) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends14ShowFriendListERKNS_7account3UidE",
        c"friend list applet (cut)",
        (Arg) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends19ShowBlockedUserListERKNS_7account3UidE",
        c"blocked user list applet (cut)",
        (Arg) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends29ShowReceivedFriendRequestListERKNS_7account3UidE",
        c"received friend request applet (cut)",
        (Arg) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends23StartFacedFriendRequestERKNS_7account3UidE",
        c"in-person friend request applet (cut)",
        (Arg) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends25StartSendingFriendRequestERKNS_7account3UidERKNS1_23NetworkServiceAccountIdERKNS0_15InAppScreenNameESA_",
        c"send friend request applet (cut)",
        (Arg, Arg, Arg, Arg) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends33ShowMethodsOfSendingFriendRequestERKNS_7account3UidE",
        c"send friend request applet (cut)",
        (Arg) => FAIL,
    ),
    service!(
        c"_ZN2nn7friends18GetBlockedUserListEPiPNS_7account23NetworkServiceAccountIdERKNS2_3UidEii",
        c"blocked user list is empty (cut)",
        blocked(*mut i32, Ptr, Arg, i32, i32) -> u32,
    ),
    // Sessions and presence
    reply!(
        c"_ZN2nn7friends28DeclareOpenOnlinePlaySessionERKNS_7account3UidE",
        c"online play session unavailable (cut)",
        (Arg) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends28DeclareOpenOnlinePlaySessionEv",
        c"online play session unavailable (cut)",
        () => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends29DeclareCloseOnlinePlaySessionERKNS_7account3UidE",
        c"online play session unavailable (cut)",
        (Arg) => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends29DeclareCloseOnlinePlaySessionEv",
        c"online play session unavailable (cut)",
        () => FAIL,
    ),
    reply!(
        c"_ZN2nn7friends12UserPresence10InitializeERKNS_7account3UidE",
        c"presence accepted, not published (cut)",
        (Ptr, Arg) => OK,
    ),
    reply!(
        c"_ZN2nn7friends12UserPresence10InitializeEv",
        c"presence accepted, not published (cut)",
        (Ptr) => OK,
    ),
    reply!(
        c"_ZN2nn7friends12UserPresence14SetDescriptionEPKc",
        c"presence accepted, not published (cut)",
        (Ptr, *const c_char) => OK,
    ),
    reply!(
        c"_ZN2nn7friends12UserPresence6CommitEv",
        c"presence accepted, not published (cut)",
        (Ptr) => OK,
    ),
];
