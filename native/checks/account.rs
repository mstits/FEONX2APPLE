//! Compare the public nn::account registrations from two separate executables.
//! The registry and stack switch are real, the picker is a synthetic front end.
use std::{
    collections::HashMap,
    ffi::{CStr, c_char, c_void},
    io::Write,
    ptr::{null, null_mut},
    sync::atomic::{AtomicI32, AtomicUsize, Ordering::Relaxed},
};

type Uid = [u64; 2];
type Handle = [u64; 3];
type Ptr = *mut u8;
type Text = *const c_char;
const USER: Uid = [0x7862_6c00_0000_0001, 0x5357_4e41_5449_5645];
const FAIL: u32 = 0x2a2;

#[repr(C)]
struct Entry {
    name: Text,
    entry: *const c_void,
    reason: Text,
    alias: Text,
}
#[repr(C)]
struct Choice {
    slot: i32,
    open: i32,
    nick: [std::mem::MaybeUninit<c_char>; 33],
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        len: &mut usize,
    ) -> *const Entry;
    fn dm_account_teardown();
    fn dm_account_pushed_users() -> u32;
}

fn handlers(names: &str) -> HashMap<&str, *const c_void> {
    let mut section = HashMap::new();
    // SAFETY: in each fixture only the account service contributes to swforce.
    unsafe {
        let mut len = 0;
        let entries = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut len,
        );
        assert!(!entries.is_null() && entries.is_aligned());
        assert_eq!(len, size_of::<[Entry; 41]>());
        for row in std::slice::from_raw_parts(entries, 41) {
            assert!(!row.entry.is_null() && row.alias.is_null());
            assert!(!row.name.is_null() && !row.reason.is_null());
            let name = CStr::from_ptr(row.name).to_str().unwrap();
            let reason = CStr::from_ptr(row.reason).to_str().unwrap();
            assert!(section.insert(name, (row.entry, reason)).is_none());
        }
    }
    let mut result = HashMap::new();
    for line in names.lines() {
        let mut fields = line.split('\t');
        let label = fields.next().unwrap();
        let name = fields.next().unwrap();
        let (entry, reason) = section
            .remove(name)
            .unwrap_or_else(|| panic!("missing {name}"));
        assert_eq!(fields.next(), Some(reason), "{label}");
        assert!(result.insert(label, entry).is_none());
    }
    assert!(section.is_empty());
    result
}

static PHASE: AtomicUsize = AtomicUsize::new(0);
static GUEST: AtomicUsize = AtomicUsize::new(0);
static CHOICE: AtomicI32 = AtomicI32::new(-1);
static WINDOW: AtomicI32 = AtomicI32::new(0);
fn sp() -> usize {
    let value: usize;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) value, options(nostack, nomem)) };
    value
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr.abs_diff(GUEST.load(Relaxed)) < 65536)
}
fn step(from: usize, to: usize) {
    assert_eq!(dm_guest_as_contains(sp()), 0, "missed guarded stack switch");
    assert_eq!(PHASE.swap(to, Relaxed), from);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_applet_enter(name: Text) {
    step(0, 1);
    println!("{:?}", unsafe { CStr::from_ptr(name) });
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_leave() {
    step(1, 0)
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_native_wait(on: i32) {
    if on != 0 { step(1, 2) } else { step(2, 1) }
}
#[unsafe(no_mangle)]
extern "C" fn dm_input_hold(on: i32) {
    if on != 0 { step(2, 3) } else { step(4, 2) }
}
#[unsafe(no_mangle)]
extern "C" fn front_metal_layer() -> Ptr {
    if WINDOW.load(Relaxed) == 0 {
        null_mut()
    } else {
        std::ptr::dangling_mut()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_user_select(
    users: *const Choice,
    n: i32,
    create: i32,
    skip: i32,
) -> i32 {
    step(3, 4);
    assert!((0..=8).contains(&n));
    println!("picker {n} {create} {skip}");
    for i in 0..n as usize {
        let choice = unsafe { &*users.add(i) };
        let nick = unsafe { CStr::from_ptr(choice.nick.as_ptr().cast()) };
        println!("{} {} {nick:?}", choice.slot, choice.open);
    }
    CHOICE.load(Relaxed)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_signal_system_event(ev: Ptr) {
    step(0, 0);
    unsafe { *ev += 1 }
}

fn main() {
    let names = std::fs::read_to_string(std::env::args_os().nth(1).unwrap()).unwrap();
    let mut entries = handlers(&names);
    // Each typed call uses the matching declaration in hle_account.c.
    macro_rules! take {
        ($label:ident ($($arg:ty),*) $(-> $ret:ty)?) => {{
            let entry = entries.remove(stringify!($label)).unwrap();
            unsafe { std::mem::transmute::<*const c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(entry) }
        }};
    }
    let init = take!(Init());
    let lists = [
        take!(ListOpen(*mut i32, *mut Uid, i32) -> u32),
        take!(ListAll(*mut i32, *mut Uid, i32) -> u32),
        take!(ListQual(*mut i32, *mut Uid, i32) -> u32),
    ];
    let picker = take!(ShowSel(*mut Uid, *const u8) -> u32);
    let create = take!(ShowCreator() -> u32);
    let pop = take!(PopOpen(*mut i32, *mut Handle, i32));
    let push = take!(PushOpen());
    let try_pre = take!(TryOpenPre(*mut Handle) -> u32);
    let pre = take!(OpenPre(*mut Handle) -> u32);
    let last = take!(LastOpened(*mut Uid) -> u32);
    let open = take!(OpenUser(*mut Handle, *const Uid) -> u32);
    let close = take!(CloseUser(*const Handle));
    let id = take!(GetUserId(*mut Uid, *const Handle) -> u32);
    let nick = take!(GetNick(Ptr, *const Uid) -> u32);
    let existence = take!(Exists(Ptr, *const Uid) -> u32);
    let count = take!(UserCount(*mut i32) -> u32);
    let load = take!(LoadImage(*mut u64, Ptr, u64, *const Uid) -> u32);
    let store = take!(StoreThumb(*const Uid, *const u8, u64) -> u32);
    let delete = take!(DeleteThumb(*const Uid) -> u32);
    let avail = take!(NsaAvail(Ptr, *const Handle) -> u32);
    let ensure = take!(EnsureNsa(*const Handle) -> u32);
    let get_id = take!(GetNsaId(Ptr, *const Handle) -> u32);
    let load_tok = take!(LoadTok(*mut u64, Ptr, u64, *const Handle) -> u32);
    let license = take!(ShowLic(*const Handle) -> u32);
    let info = take!(LoadNaInfo(Ptr, *const Handle, Ptr, u64) -> u32);
    let ensure_async = take!(EnsureTokAsync(Ptr, *const Handle) -> u32);
    let events = [
        take!(AcGetEv(Ptr, Ptr) -> u32),
        take!(NaGetEv(Ptr, Ptr) -> u32),
    ];
    let results = [take!(AcGetRes(Ptr) -> u32), take!(NaGetRes(Ptr) -> u32)];
    let construct = take!(NaCtor(Ptr));
    let destruct = take!(NaDtor(Ptr));
    let authorize = take!(NaCreate(Ptr, *const Handle, *const u8, Ptr, u64) -> u32);
    let getters = [
        take!(NaGetTok(Ptr, *mut u64, Ptr, u64) -> u32),
        take!(NaGetCode(Ptr, *mut u64, Ptr, u64) -> u32),
        take!(NaGetState(Ptr, *mut u64, Ptr, u64) -> u32),
    ];
    let cancel = take!(AcCancel(Ptr) -> u32);
    let done = take!(AcHasDone(Ptr, Ptr) -> u32);
    let drop_async = take!(AcDtor(Ptr));
    let assign = take!(AcMove(Ptr, Ptr) -> Ptr);
    assert!(entries.is_empty());

    let registry = format!("{}.users", std::env::var("DM_SAVE").unwrap());
    for i in 0..512u32 {
        let mask = (i.wrapping_mul(197) & 255) | 1;
        std::fs::write(
            &registry,
            format!("nxnative-users-2 {mask:02x}\nname 1 Tester\n"),
        )
        .unwrap();
        let incoming = match i % 17 {
            0 => "0x1".into(),
            1 => "100".into(),
            2 => "+3".into(),
            _ => format!("{:04X}", i.wrapping_mul(61) & 255),
        };
        // SAFETY: this driver is single threaded, with only synchronous stubs.
        unsafe {
            std::env::set_var("DM_OPEN_USERS", incoming);
            std::env::set_var("DM_USER", ((i % 8) + 1).to_string());
        }
        GUEST.store(if i < 256 { 0 } else { sp() }, Relaxed);
        WINDOW.store(i32::from(i % 5 != 0), Relaxed);
        CHOICE.store((i % 13) as i32 - 3, Relaxed);
        let mut settings = [0u8; 136];
        let uid = |k: u64| [USER[0] + k, USER[1]];
        for k in 0..8 {
            if i & (1 << k) != 0 {
                let [a, b] = uid(k as u64);
                settings[k * 16..k * 16 + 8].copy_from_slice(&a.to_le_bytes());
                settings[k * 16 + 8..k * 16 + 16].copy_from_slice(&b.to_le_bytes());
            }
        }
        for (k, option) in settings[128..133].iter_mut().enumerate() {
            *option = (((i * 103) >> k) & 1) as u8;
        }
        let target = uid((i / 4 % 10) as u64);
        let mut out = [u64::MAX; 2];
        let max = (i % 12) as i32 - 2;
        let mut n = -1;
        let mut byte = 0xff;
        let mut handles = [[u64::MAX; 3]; 8];
        let mut h = [0u64; 3];
        let mut duplicate = h;
        let mut named = h;
        let mut name = [0xccu8; 34];
        let mut bytes = [0xddu8; 675];
        let buf = bytes.as_mut_ptr();
        let mut backing = [0xabu8; 128];
        let ctx = backing.as_mut_ptr();
        // SAFETY: all output buffers have room for their maximum advertised
        // payload. Null pointers are used only where the pinned handler checks.
        unsafe {
            dm_account_teardown();
            init();
            assert_eq!(dm_account_pushed_users(), 0);
            assert_eq!(last(&mut out), 0);
            println!("last {out:?}");
            pop(&mut n, handles.as_mut_ptr(), max);
            println!("pop {n} {handles:?}");
            pop(&mut n, null_mut(), 8);
            assert_eq!(n, 0);
            assert_eq!(try_pre(&mut h), 1);
            assert_eq!(pre(&mut duplicate), 0);
            assert_ne!(h, duplicate);
            let status = open(&mut named, &target);
            println!("open {status} {h:?} {duplicate:?} {named:?}");
            close(&h);
            close(&h);
            close(null());
            let mut forged = duplicate;
            forged[0] ^= 0x80;
            close(&forged);
            assert_eq!(id(&mut out, &forged), 0);
            assert_eq!(&out, &forged[..2]);
            push();
            println!("push {}", dm_account_pushed_users());
            assert_eq!(last(&mut out), 0);
            println!("last {out:?}");
            let options = if i % 19 == 0 {
                null()
            } else {
                settings.as_ptr()
            };
            let status = picker(&mut out, options);
            println!("select {status} {out:?} create {}", create());
            assert_eq!(PHASE.load(Relaxed), 0);
            println!("count {} {n}", count(&mut n));
            for list in lists {
                let mut users = [[u64::MAX; 2]; 8];
                let dest = if i % 13 == 0 {
                    null_mut()
                } else {
                    users.as_mut_ptr()
                };
                let status = list(&mut n, dest, max);
                println!("list {status} {n} {users:?}");
            }
            assert_eq!(existence(&mut byte, &target), 0);
            println!(
                "exists {byte} nickname {} {name:?}",
                nick(name.as_mut_ptr(), &target)
            );
            assert_eq!(ensure(&duplicate), 0x27c);
            assert_eq!(get_id(buf, &duplicate), FAIL);
            assert_eq!(license(&duplicate), FAIL);
            assert_eq!(info(ctx, &duplicate, buf, 64), FAIL);
            assert_eq!(ensure_async(ctx, &duplicate), FAIL);
            assert_eq!(avail(&mut byte, &duplicate), 0);
            assert_eq!(byte, 0);
            let mut len = 138;
            assert_eq!(load_tok(&mut len, buf, 64, &duplicate), FAIL);
            assert_eq!(len, 0);
            construct(ctx);
            assert_eq!(authorize(ctx, &duplicate, settings.as_ptr(), buf, 64), FAIL);
            for (event, result) in events.into_iter().zip(results) {
                assert_eq!(event(ctx, &mut byte), 0);
                assert_eq!(result(ctx), FAIL);
            }
            assert_eq!(byte, 2);
            for get in getters {
                len = 244;
                assert_eq!(get(ctx, &mut len, buf, 64), FAIL);
                assert_eq!(len, 0);
                assert_eq!(get(ctx, null_mut(), null_mut(), 0), FAIL);
            }
            destruct(ctx);
            assert_eq!(cancel(ctx), 0);
            assert_eq!(done(ctx, &mut byte), 0);
            assert_eq!(byte, 1);
            assert_eq!(assign(ctx, buf), ctx);
            drop_async(ctx);
            assert_eq!(backing, [0xab; 128]);
            assert_eq!(bytes, [0xdd; 675]);
            let size = match i % 9 {
                0 => 0,
                1 => 669,
                2 => 670,
                3 => u64::MAX,
                _ => (i as u64 * 43) % 675,
            };
            assert_eq!(load(&mut len, null_mut(), size, &target), 0);
            assert_eq!(len, 670);
            assert_eq!(load(null_mut(), buf, size, &target), 0);
            assert_eq!(store(&target, buf, len), 0);
            assert_eq!(delete(&target), 0);
            std::io::stdout().write_all(&bytes).unwrap();
            close(&duplicate);
            close(&named);
            // Leave handed-off sessions open to exercise teardown as well.
        }
    }
    unsafe { dm_account_teardown() };
}
