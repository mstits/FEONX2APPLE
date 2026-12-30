//! Compare the real service section with a synthetic keyboard and guest.
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
};

type P = *mut c_void;
type Text = *const c_char;
type Callback = extern "C" fn();
type StringCallback = extern "C" fn(*const Change);

#[repr(C)]
struct Entry {
    name: Text,
    handler: P,
    reason: Text,
    alias: Text,
}
#[repr(C)]
struct Buffer {
    bytes: *mut u8,
    capacity: usize,
}
#[repr(C)]
struct Change {
    text: [u16; 502],
    length: i32,
    start: i32,
    end: i32,
    cursor: i32,
}

unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        len: *mut usize,
    ) -> *const Entry;
    static mut g_swkbd_name_panel: i32;
    static mut g_swkbd_numeric_max: i32;
    static mut g_swkbd_unfilter: Option<extern "C" fn() -> i32>;
    fn swkbd_u16_to_u8(input: *const u16, count: usize, out: *mut c_char, cap: usize) -> usize;
    fn swkbd_u8_to_u16(input: Text, limit: usize, out: *mut u16, cap: usize) -> usize;
}

fn services() -> BTreeMap<&'static str, P> {
    let mut bytes = 0;
    let mut entries = BTreeMap::new();
    let mut hooks = BTreeMap::new();
    // Both executables link exactly one set of immutable swforce entries.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut bytes,
        );
        assert_eq!(size_of::<Entry>(), 32);
        assert_eq!(bytes, 31 * 32);
        assert!(!p.is_null() && p.is_aligned());
        for e in std::slice::from_raw_parts(p, 31) {
            assert!(
                !e.handler.is_null()
                    && !e.name.is_null()
                    && !e.reason.is_null()
                    && e.alias.is_null()
            );
            let key = CStr::from_ptr(e.name).to_str().unwrap();
            assert!(
                entries
                    .insert(key, (e.handler, CStr::from_ptr(e.reason)))
                    .is_none()
            );
        }
        for line in include_str!(env!("FEO_KEYBOARD_NAMES")).lines() {
            let (id, name) = line.split_once(' ').unwrap();
            let (handler, reason) = entries.remove(name).unwrap();
            assert!(hooks.insert(id, handler).is_none());
            println!("{id} {name} {reason:?}");
        }
    }
    assert!(entries.is_empty());
    hooks
}

thread_local! {
    static TRIAL:Cell<usize>=const{Cell::new(0)};
    static STACK:Cell<usize>=const{Cell::new(0)};
    static ENTRIES:Cell<usize>=const{Cell::new(0)};
    static HELD:Cell<bool>=const{Cell::new(false)};
    static FROZEN:Cell<bool>=const{Cell::new(false)};
    static APPLET:Cell<bool>=const{Cell::new(false)};
    static REENTER:Cell<Option<(P,unsafe extern "C" fn(P)->i32)>>=const{Cell::new(None)};
}

fn sp() -> usize {
    let s: usize;
    unsafe { core::arch::asm!("mov {}, sp",out(reg) s,options(nostack,nomem)) };
    s
}

fn guest(s: usize) -> bool {
    STACK.get() != 0 && s.abs_diff(STACK.get()) < 65536
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    if guest(addr) {
        ENTRIES.set(ENTRIES.get() + 1);
        return 1;
    }
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_major() -> i32 {
    [-1, 0, 1, 2, 3, 4, 5, 6, 11, 16, 17, 18, 19, 22][TRIAL.get() % 14]
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_swkbd_workbuf_offset() -> usize {
    if TRIAL.get().is_multiple_of(5) {
        0x560
    } else {
        0
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_enter(name: Text) {
    assert!(!guest(sp()) && !APPLET.replace(true));
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"software keyboard");
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_leave() {
    assert!(APPLET.replace(false));
}
#[unsafe(no_mangle)]
extern "C" fn dm_input_hold(on: i32) {
    assert_ne!(HELD.replace(on != 0), on != 0);
}
#[unsafe(no_mangle)]
extern "C" fn guest_clock_freeze_for(reason: i32, on: i32) {
    assert_eq!(reason, 2);
    assert!(!APPLET.get());
    assert_ne!(FROZEN.replace(on != 0), on != 0);
}
#[unsafe(no_mangle)]
extern "C" fn front_metal_layer() -> P {
    if TRIAL.get().is_multiple_of(7) {
        null_mut()
    } else {
        std::ptr::dangling_mut()
    }
}
#[unsafe(no_mangle)]
extern "C" fn front_text_input(
    title: Text,
    sub: Text,
    guide: Text,
    initial: Text,
    min: i32,
    max: i32,
    out: *mut c_char,
    cap: i32,
) -> i32 {
    assert!(!guest(sp()));
    assert_ne!(FROZEN.get(), APPLET.get());
    assert_ne!(front_metal_layer().is_null(), HELD.get());
    let fields = [title, sub, guide, initial].map(|x| unsafe { CStr::from_ptr(x) });
    println!("prompt {fields:?} {min} {max} {cap} {}", unsafe {
        g_swkbd_numeric_max
    });
    let i = TRIAL.get();
    let word = [c"", c"abc", c"Δ⚓", c"A🏕ℝ", c"àb_cd", c"👩‍🚀", c"é🕊☀"][i % 7];
    let b = word.to_bytes_with_nul();
    assert!(cap >= b.len() as i32);
    unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), out.cast(), b.len()) };
    [-1, 0, 1, 1, 1][i % 5]
}

extern "C" fn unfilter() -> i32 {
    assert!(!guest(sp()));
    println!("unfiltered");
    1
}

extern "C" fn cancel() {
    println!("cancel");
}
extern "C" fn init() {
    println!("init");
}
extern "C" fn release() {
    println!("release");
}
extern "C" fn finished() {
    println!("finished");
}
fn report(name: &str, arg: *const Change) {
    assert!(!guest(sp()));
    let c = unsafe { &*arg };
    assert!((0..=500).contains(&c.length));
    assert_eq!(c.length, c.cursor);
    assert!(c.text[c.length as usize..].iter().all(|&x| x == 0));
    println!(
        "{name} {} {} {} {:?}",
        c.length,
        c.start,
        c.end,
        &c.text[..c.length as usize]
    );
    // The guest can re-enter the host from a callback. The slot lock must
    // have been released before that callback was dispatched.
    if let Some((kb, calc)) = REENTER.take() {
        println!("nested {}", unsafe { calc(kb) });
    }
}
extern "C" fn changed(arg: *const Change) {
    report("changed", arg);
}
extern "C" fn enter(arg: *const Change) {
    report("enter", arg);
}

fn codecs(i: usize) {
    let mut state = (i as u32 + 1) * 13;
    let mut next = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        state >> 8
    };
    let mut wide: [u16; 24] = std::array::from_fn(|_| next() as u16);
    wide[..6].copy_from_slice(&[65, 0xd855, 0xd800, 0xdc00, 0xdfff, 0xfffe]);
    let mut narrow: [u8; 28] = std::array::from_fn(|_| next() as u8);
    narrow[27] = 0;
    for cap in 0..=32 {
        let mut a = [0x5au8; 34];
        let mut b = [0xa55au16; 34];
        unsafe {
            let n = swkbd_u16_to_u8(wide.as_ptr(), i % 25, a.as_mut_ptr().add(1).cast(), cap);
            let m = swkbd_u8_to_u16(narrow.as_ptr().cast(), i % 29, b.as_mut_ptr().add(1), cap);
            assert!(
                a[cap + 1..].iter().all(|&x| x == 0x5a)
                    && b[cap + 1..].iter().all(|&x| x == 0xa55a)
            );
            assert!(cap == 0 || (n < cap && m < cap && a[n + 1] == 0 && b[m + 1] == 0));
            println!("codec {n} {m} {a:?} {b:?}");
        }
    }
}

fn main() {
    let table = services();
    let mut tested = BTreeSet::new();
    // SAFETY: each use spells out the signature of the corresponding
    // pinned HLE_FORCE, IKB_IGNORE or IKB_IGNORE_CB declaration.
    macro_rules! call {
        ($id:expr, ($($ty:ty),*) $(-> $ret:ty)?)=>{{
            let id=$id;
            tested.insert(id);
            std::mem::transmute::<P,unsafe extern "C" fn($($ty),*) $(-> $ret)?>(table[id])
        }}
    }
    for i in 0..256 {
        codecs(i);
        TRIAL.set(i);
        let mut arg = [0u8; 0x580];
        let max = [-1_i32, 0, 1, 2, 4, 16, 500, 501, i32::MAX][i % 9];
        let min = (i % 12) as i32 - 1;
        arg[0x3ac..0x3b0].copy_from_slice(&max.to_ne_bytes());
        arg[0x3b0..0x3b4].copy_from_slice(&min.to_ne_bytes());
        arg[0x3bd] = (i % 2) as u8;
        arg[0x3c0..0x3c4].copy_from_slice(&4_i32.to_ne_bytes());
        arg[0x3c4..0x3c8].copy_from_slice(&((i % 11) as i32).to_ne_bytes());
        let mut work = [0u16; 16];
        work[2..13].copy_from_slice(&[
            65,
            0xd800,
            0xdc01,
            0xd850,
            i as u16 + 1,
            0xdc12,
            48,
            49,
            50,
            51,
            0,
        ]);
        for (j, offset) in [0x3e0, 0x400, 0x4d0, 0x518, 0x560].into_iter().enumerate() {
            // Each layout contains a different valid string if read.
            if !i.is_multiple_of(13) {
                arg[offset..offset + 8]
                    .copy_from_slice(&(work[j..].as_ptr() as usize).to_ne_bytes());
            }
        }
        for (off, n) in [(0x24, 65), (0xa6, 129), (0x1a8, 257)] {
            for k in 0..=(i % n) {
                let unit = [0x3c0u16, 0xd83d, 0xde01, 0xdc04, 0x41][(i + k) % 5];
                arg[off + 2 * k..off + 2 * k + 2].copy_from_slice(&unit.to_ne_bytes());
            }
        }
        let mut text = [0x41u16; 502];
        if i % 8 != 0 {
            text[i % 17] = 0;
        }
        let mut appear = [0u8; 0x24];
        appear[0x20..].copy_from_slice(&max.to_ne_bytes());
        for guarded in [false, true] {
            STACK.set(if guarded { sp() } else { 0 });
            ENTRIES.set(0);
            let mut output = [0xacu8; 72];
            let cap = if i % 31 == 1 { 0 } else { 2 + i % 64 };
            let mut b = Buffer {
                bytes: if i % 23 == 0 {
                    null_mut()
                } else {
                    output[2..].as_mut_ptr()
                },
                capacity: cap,
            };
            let mut kb = 0u64;
            let k = (&raw mut kb).cast();
            unsafe {
                g_swkbd_name_panel = (i % 3 != 0) as i32;
                g_swkbd_numeric_max = i as i32;
                g_swkbd_unfilter = if i % 4 == 0 { None } else { Some(unfilter) };
                let show = call!("Show",(P,*const u8)->u32);
                let r = show((&raw mut b).cast(), arg.as_ptr());
                assert_eq!({ g_swkbd_numeric_max }, -1);
                assert_eq!(b.capacity, cap);
                assert!(
                    output[..2]
                        .iter()
                        .chain(&output[2 + cap..])
                        .all(|&c| c == 0xac)
                );
                println!("show {r} {output:?}");
                assert!(!HELD.get() && !APPLET.get() && !FROZEN.get());
                let calc = call!("Calc",(P)->i32);
                let init_kb = call!("Init",(P,P)->u32);
                assert_eq!(init_kb(k, null_mut()), 1);
                if i % 3 == 0 {
                    println!("early {}", calc(k));
                }
                call!("SetFinInit", (P, Callback))(k, init);
                call!("SetCancel", (P, Callback))(k, cancel);
                call!("SetMoved", (P, P))(k, null_mut());
                call!("SetFinished", (P, Callback))(k, finished);
                if i % 7 != 2 {
                    call!("SetEnter", (P, StringCallback))(k, enter);
                }
                if i % 9 != 1 {
                    call!("SetChanged", (P, StringCallback))(k, changed);
                }
                assert_eq!(call!("SetDict",(P,P)->u32)(k, null_mut()), 0);
                assert_eq!(call!("UnsetDict",(P)->u32)(k), 0);
                assert_eq!(call!("SetWords",(P,P)->u32)(k, null_mut()), 0);
                assert_eq!(call!("UnsetWords",(P)->u32)(k), 0);
                if i % 4 == 0 {
                    println!("late {}", calc(k));
                }
                call!("SetReleased", (P, Callback))(k, release);
                call!("SetText", (P, *const u16))(
                    k,
                    if i % 13 == 0 { null() } else { text.as_ptr() },
                );
                call!("SetCursor", (P, i32))(k, min);
                call!("SetWinMode", (P, i32))(k, max);
                for id in ["SetFooterA", "SetKeyA", "SetKeyScale"] {
                    call!(id, (P, f32))(k, i as f32 * 0.125);
                }
                call!("SetKeyMove", (P, f32, f32))(k, 0.5, -2.);
                call!("SetTouch", (P, u32))(k, i as u32);
                call!("SetHwKbd", (P, u32))(k, i as u32);
                assert_eq!(call!("TouchHit",(P,i32,i32)->u32)(k, min, max), 0);
                assert_eq!(call!("MaxH",(P)->i32)(k), 400);
                assert_eq!(call!("GetImage",(P,P,usize)->u32)(k, null_mut(), 0), 0);
                let (mut w, mut h) = (0, 0);
                call!("WinSize", (P, *mut i32, *mut i32))(k, &mut w, &mut h);
                assert_eq!((w, h), (1280, 720));
                call!("Appear", (P, *const u8))(
                    k,
                    if i % 3 == 0 { null() } else { appear.as_ptr() },
                );
                let hide = call!("Disappear", (P));
                if i % 8 == 0 {
                    hide(k);
                }
                println!("first {}", calc(k));
                if i % 8 == 1 {
                    hide(k);
                }
                REENTER.set(Some((k, calc)));
                println!("second {}", calc(k));
                REENTER.set(None);
                hide(k);
                println!("closed {}", calc(k));
                call!("Dtor", (P))(k);
                let finalize = call!("Fin", (P));
                finalize(k);
                // A fifth registration must leave all four resident slots
                // intact. Release one slot and reuse it without callbacks.
                let mut handles = [0u64; 5];
                let keys = std::array::from_fn::<P, 5, _>(|n| handles.as_mut_ptr().add(n).cast());
                for key in keys {
                    assert_eq!(init_kb(key, null_mut()), 1);
                }
                assert_eq!(calc(keys[4]), 0);
                for key in &keys[..4] {
                    assert_eq!(calc(*key), 1);
                }
                finalize(keys[i % 4]);
                let last = keys[4];
                assert_eq!(init_kb(last, null_mut()), 1);
                call!("Appear", (P, *const u8))(last, null());
                assert_eq!(calc(last), 3);
                assert_eq!(calc(last), 1);
                for key in keys {
                    finalize(key);
                }
                assert!(!HELD.get() && !FROZEN.get() && !APPLET.get());
                assert_eq!(ENTRIES.get() > 0, guarded);
                // UTF-16 with one byte has no room even for its terminator.
                // The C reference underflows this capacity, so test Rust alone.
                #[cfg(feo_keyboard)]
                if i == 18 && std::env::var_os("DM_KBD").is_some() {
                    let mut tiny = [0x55u8; 3];
                    b.bytes = tiny[1..].as_mut_ptr();
                    b.capacity = 1;
                    assert_eq!(show((&raw mut b).cast(), arg.as_ptr()), 0);
                    assert_eq!(tiny, [0x55, 0, 0x55]);
                }
            }
            STACK.set(0);
        }
    }
    assert_eq!(tested.len(), table.len());
}
