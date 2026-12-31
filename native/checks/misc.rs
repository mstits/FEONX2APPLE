//! Resolve every miscellaneous service through the linked Mach-O tables. Synthetic
//! backends record forwarded arguments without opening a single socket.
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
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
        len: *mut usize,
    ) -> *const Entry;
}

fn table(section: &CStr) -> BTreeMap<&'static str, &'static Entry> {
    let mut size = 0;
    let mut table = BTreeMap::new();
    // SAFETY: Each test section contains immutable hle_force_ent records.
    unsafe {
        let ptr = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            section.as_ptr(),
            &mut size,
        );
        assert!(!ptr.is_null() && ptr.is_aligned());
        assert_eq!(size, 152 * size_of::<Entry>());
        for entry in std::slice::from_raw_parts(ptr, 152) {
            assert!(!entry.handler.is_null() && entry.alias.is_null());
            assert!(!entry.name.is_null() && !entry.reason.is_null());
            let name = CStr::from_ptr(entry.name).to_str().unwrap();
            assert!(table.insert(name, entry).is_none(), "{name}");
        }
    }
    table
}

type Calls = Vec<(&'static str, Vec<usize>)>;
thread_local! {
    static GUEST: Cell<usize> = const { Cell::new(0) };
    static ENABLED: Cell<i32> = const { Cell::new(0) };
    static CALLS: RefCell<Calls> = const { RefCell::new(Vec::new()) };
}

fn sp() -> usize {
    let addr;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) addr, options(nostack, nomem)) };
    addr
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr.abs_diff(GUEST.get()) < 65536)
}

fn record(name: &'static str, args: Vec<usize>) {
    assert_eq!(
        dm_guest_as_contains(sp()),
        0,
        "{name} stayed on the guest stack"
    );
    CALLS.with_borrow_mut(|calls| calls.push((name, args)));
}

macro_rules! mock {
    ($name:ident ($($arg:ident : $ty:ty),*) -> $result:ty, $answer:expr) => {
        #[unsafe(no_mangle)]
        extern "C" fn $name($($arg: $ty),*) -> $result {
            record(stringify!($name), vec![$($arg as usize),*]);
            $answer
        }
    };
}
mock!(hle_bind_system_event(e: Ptr, auto: i32) -> (), ());
mock!(dm_applet_leave() -> (), ());
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_applet_enter(name: Text) {
    let name = unsafe { CStr::from_ptr(name) };
    assert!(name == c"error" || name == c"shop");
    record("enter", vec![usize::from(name == c"shop")]);
}

mock!(hle_signal_system_event(e: Ptr) -> (), ());
mock!(dm_net_enabled() -> i32, ENABLED.get());
mock!(dm_native_image_blank_free(handle: u32) -> (), ());
mock!(dm_native_image_blank(w: u32, h: u32) -> u32, w << 16 | h);

unsafe extern "C" {
    fn dm_native_window_offscreen_handle() -> Ptr;
    fn dm_native_window_offscreen(native: *const c_void) -> i32;
    fn reference_window_offscreen_handle() -> Ptr;
    fn reference_window_offscreen(native: *const c_void) -> i32;
}

// A synthetic SDK table with a pre-resolved host slot, an unknown method,
// a different guest module as terminator and two header words.
static SDK: [usize; 12] = [
    0xfeed, 0xdead, 0x10000, 0x10001, 0x10002, 0x10003, 0x10004, 0x10005, 0x10006, 0x20000,
    0x10007, 0x30000,
];
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: Text) -> Ptr {
    let name = unsafe { CStr::from_ptr(name) }.to_str().unwrap();
    if name.starts_with("_ZTV") {
        return if std::env::args_os().len() == 1 {
            std::ptr::null_mut()
        } else {
            SDK.as_ptr().cast_mut().cast()
        };
    }
    let suffix = name.strip_prefix("_ZN2nn3ngc15ProfanityFilter").unwrap();
    let index = match suffix {
        "17GetContentVersionEv" => 0,
        "19CheckProfanityWordsEPjjPPKcm" => 1,
        "19CheckProfanityWordsEPjjPPKDsm" => 2,
        "19CheckProfanityWordsEPjjPPKtm" => 3,
        "24MaskProfanityWordsInTextEPiPcj" => 4,
        "24MaskProfanityWordsInTextEPiPDsj" => 5,
        "24MaskProfanityWordsInTextEPiPtj" => 6,
        _ => return std::ptr::null_mut(),
    };
    (0x10000 + index) as Ptr
}
#[unsafe(no_mangle)]
extern "C" fn module_of(address: *const c_void) -> Ptr {
    if address == SDK.as_ptr().cast() || (0x10000..0x20000).contains(&address.addr()) {
        SDK.as_ptr().cast_mut().cast()
    } else if address.addr() == 0x30000 {
        address.cast_mut()
    } else {
        std::ptr::null_mut()
    }
}

struct Signature {
    name: &'static str,
    result: &'static str,
    function: &'static str,
    params: Vec<&'static str>,
}
fn signatures() -> Vec<Signature> {
    let src = include_str!("../../engine/dm/host/hle_misc.c");
    let mut signatures = Vec::new();
    for decl in src.split("\nHLE_FORCE(\"").skip(1) {
        let mut fields = decl.splitn(4, '"');
        let name = fields.next().unwrap();
        let args = fields.nth(2).unwrap().strip_prefix(',').unwrap();
        let mut args = args.split_once(')').unwrap().0.split(',').map(str::trim);
        let result = args.next().unwrap();
        let function = args.next().unwrap();
        let params = args.filter(|s| *s != "void").collect::<Vec<_>>();
        assert!(params.len() <= 7);
        signatures.push(Signature {
            name,
            result,
            function,
            params,
        });
    }
    for decl in src.split("\nSTPL_PAD(\"").skip(1) {
        let (name, rest) = decl.split_once("\", ").unwrap();
        signatures.push(Signature {
            name,
            result: "int",
            function: rest.split_once(')').unwrap().0,
            params: vec!["void *out", "int n", "const void *id"],
        });
    }
    signatures
}

const STRIDE: usize = 32;
type Arena = [u64; 7 * STRIDE];
fn arguments(sig: &Signature, data: &mut Arena, i: usize) -> [usize; 7] {
    let mut args = [0; 7];
    for (j, p) in sig.params.iter().enumerate() {
        args[j] = if p.contains('*') {
            data.as_mut_ptr().wrapping_add(STRIDE * j + 2).addr()
        } else {
            (i + j * 257).wrapping_mul(0xf3ad_b66e_1d35_83d1)
        };
    }
    match sig.function {
        "h_aoc_List" => {
            args[1] = (i * 17 % 2017).wrapping_sub(10);
            args[2] = (i * 7 % 59).wrapping_sub(3);
        }
        "h_ngc_Check" => args[4] = i % 57,
        "h_chat_LocalInit" | "h_chat_RemoteInit" => {
            args[1] = [31, 32, 1920, 1921, 1280, 384, 32 + i][i % 7];
            args[2] = [31, 32, 1080, 1081, 216, 720, 300, 32 + i][i % 8];
            args[3] = i % 6;
        }
        "h_chat_LocalImage" | "h_chat_RemoteImage" | "h_chat_LocalFini" | "h_chat_RemoteFini" => {
            if !i.is_multiple_of(5) {
                data[2] = 0x6d43_6d44 | ((i % 4 + 1) as u64) << 32;
            }
            args[1] = (i % 7).wrapping_sub(1);
        }
        "h_ec_SsaInit" | "h_ec_SsaIsAvail" | "h_ec_SsaFini" | "h_ec_SsaCtor" | "h_ec_SsaDtor" => {
            args[0] = if i.is_multiple_of(11) {
                0
            } else {
                args[0] + 8 * (i % 64)
            };
        }
        _ => (),
    }
    if i.is_multiple_of(7) {
        match sig.function {
            "h_chat_ReadAudio" | "h_chat_LocalCamMode" | "h_ngc_Ctor" => args[0] = 0,
            "h_ec_ArGetSize" | "h_ngc_Mask8" | "h_ngc_Mask16" | "h_ngc_Mask16c" => args[1] = 0,
            _ => (),
        }
    }
    args
}

// Exercise actual methods via the vptr, avoiding a comparison of process
// addresses between implementations. Inspect both C++ header words too.
fn virtual_methods(addr: usize, i: usize) {
    // SAFETY: The constructor installs a process-lifetime table, beginning
    // two words before its address point. Each signature matches the SDK slot.
    unsafe {
        let v = std::slice::from_raw_parts((addr as *const usize).sub(2), 12);
        assert_eq!(&v[..2], &SDK[..2]);
        assert_eq!(v[9], SDK[9]);
        assert_eq!(v[11], 0);
        let obj = std::ptr::null_mut();
        let mut masks = [u32::MAX; 64];
        let version: extern "C" fn(Ptr) -> u32 = std::mem::transmute(v[2]);
        assert_eq!(version(obj), 1);
        let unknown: extern "C" fn() -> u32 = std::mem::transmute(v[10]);
        assert_eq!(unknown(), 0);
        for &f in &v[3..6] {
            let check: extern "C" fn(Ptr, *mut u32, u32, *mut Text, u64) -> u32 =
                std::mem::transmute(f);
            masks.fill(u32::MAX);
            let n = i % 64;
            assert_eq!(
                check(
                    obj,
                    masks.as_mut_ptr(),
                    i as u32,
                    std::ptr::null_mut(),
                    n as u64
                ),
                0
            );
            assert!(masks[..n].iter().all(|&m| m == 0));
            assert_eq!(masks[n], u32::MAX);
        }
        for &f in &v[6..9] {
            let mask: extern "C" fn(Ptr, *mut i32, Ptr, u32) -> u32 = std::mem::transmute(f);
            let mut n = 88;
            assert_eq!(mask(obj, &mut n, obj, i as u32), 0);
            assert_eq!(n, 0);
        }
    }
}

#[derive(Default)]
struct Identities {
    events: BTreeMap<&'static str, usize>,
    table: Option<usize>,
}
impl Identities {
    fn invoke(
        &mut self,
        entry: &Entry,
        sig: &Signature,
        args: [usize; 7],
        data: &mut Arena,
        i: usize,
        reference: bool,
    ) -> ([usize; 2], Calls) {
        let (value, high, zoom): (usize, usize, u32);
        // SAFETY: All arguments fit x0-x6 plus s0, with live, bounded buffers.
        // The two-word Uid returns in x0/x1 and the zoom float returns in s0.
        unsafe {
            core::arch::asm!(
                "blr x9",
                in("x9") entry.handler,
                inlateout("x0") args[0] => value,
                inlateout("x1") args[1] => high,
                in("x2") args[2], in("x3") args[3], in("x4") args[4],
                in("x5") args[5], in("x6") args[6],
                inlateout("v0") args[0] as u32 => zoom,
                clobber_abi("C")
            );
        }
        let mut calls = CALLS.take();
        let mut result = match sig.result {
            "void" => [0, 0],
            "Result" | "int" | "uint32_t" | "unsigned" => [value as u32 as usize, 0],
            "size_t" | "uint64_t" | "void *" => [value, 0],
            "chat_uid_t" => [value, high],
            "float" => [zoom as usize, 0],
            _ => panic!("Unknown result {}", sig.result),
        };
        match sig.function {
            "h_ec_GetPurchased" | "h_stpl_ConnEv" | "h_ec_ArGetEvent" => {
                assert!(value != 0 && value.is_multiple_of(16));
                if let Some(old) = self.events.insert(sig.function, value) {
                    assert_eq!(old, value);
                }
                if let Some((_, args)) = calls.first_mut() {
                    assert_eq!(args[0], value);
                    args[0] = 0;
                }
                result = [0, 0];
            }
            "h_chat_VcamWindow" => unsafe {
                let window = value as Ptr;
                assert!(!window.is_null());
                assert_eq!(reference_window_offscreen(window), i32::from(reference));
                assert_eq!(dm_native_window_offscreen(window), i32::from(!reference));
                assert_eq!(
                    window,
                    if reference {
                        reference_window_offscreen_handle()
                    } else {
                        dm_native_window_offscreen_handle()
                    }
                );
                result = [0, 0];
            },
            "h_ngc_Ctor" if args[0] != 0 && std::env::args_os().len() != 1 => {
                let vtable = data[2] as usize;
                assert_eq!(*self.table.get_or_insert(vtable), vtable);
                virtual_methods(vtable, i);
                data[2] = 0;
            }
            _ => (),
        }
        (result, calls)
    }
}

// Race the initial scan and event binding before the serial trials. Every
// caller should see the same complete snapshot and borrowed purchase event.
fn first_access(table: &BTreeMap<&str, &Entry>) {
    let lookup = |name: &str| table[name].handler;
    // SAFETY: Each type matches its registered C function. The listing has
    // room for all 2000 possible indices, including in the first-use race.
    let count: extern "C" fn() -> i32 =
        unsafe { std::mem::transmute(lookup("_ZN2nn3aoc17CountAddOnContentEv")) };
    let list: extern "C" fn(*mut i32, i32, i32) -> i32 =
        unsafe { std::mem::transmute(lookup("_ZN2nn3aoc16ListAddOnContentEPiii")) };
    let purchase: extern "C" fn() -> Ptr =
        unsafe { std::mem::transmute(lookup("_ZN2nn2ec17GetPurchasedEventEv")) };
    let barrier = std::sync::Barrier::new(8);
    let expected: Vec<i32> = (1..=2000).filter(|i| i % 11 != 0).collect();
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for i in 0..8 {
            let expected = &expected;
            let barrier = &barrier;
            workers.push(scope.spawn(move || {
                let mut values = [0; 2000];
                barrier.wait();
                if i % 2 == 0 {
                    assert_eq!(count(), expected.len() as i32);
                }
                assert_eq!(list(values.as_mut_ptr(), -5, 2000), expected.len() as i32);
                assert_eq!(&values[..expected.len()], expected);
                assert_eq!(values[expected.len()], 0);
                barrier.wait();
                let event = purchase() as usize;
                assert_ne!(event, 0);
                let calls = CALLS.take();
                if !calls.is_empty() {
                    assert_eq!(calls, vec![("hle_bind_system_event", vec![event, 0])]);
                }
                (event, calls.len())
            }));
        }
        let mut bound = 0;
        let mut identity = None;
        for worker in workers {
            let (event, n) = worker.join().unwrap();
            assert_eq!(*identity.get_or_insert(event), event);
            bound += n;
        }
        assert_eq!(bound, 1);
    });
}

fn accessor_lifetimes(table: &BTreeMap<&str, &Entry>) {
    let lookup = |name: &str| table[name].handler;
    // SAFETY: These signatures match the guest entry points. All distinct
    // addresses stay live until the final library-wide reset.
    let init: extern "C" fn(Ptr, *const c_void) -> u32 = unsafe {
        std::mem::transmute(lookup(
            "_ZN2nn2ec19ShopServiceAccessor10InitializeERKNS0_11ShopServiceE",
        ))
    };
    let fini: extern "C" fn(Ptr) -> u32 =
        unsafe { std::mem::transmute(lookup("_ZN2nn2ec19ShopServiceAccessor8FinalizeEv")) };
    let ctor: extern "C" fn(Ptr) =
        unsafe { std::mem::transmute(lookup("_ZN2nn2ec19ShopServiceAccessorC1Ev")) };
    let available: extern "C" fn(*const c_void) -> u32 =
        unsafe { std::mem::transmute(lookup("_ZNK2nn2ec19ShopServiceAccessor11IsAvailableEv")) };
    let clear: extern "C" fn() =
        unsafe { std::mem::transmute(lookup("_ZN2nn2ec31FinalizeForShopServiceAccessorsEv")) };
    let mut objects = [[0xa5u8; 80]; 67];
    let mut live = [false; 67];
    let service = 1u32;
    for i in 0..256 {
        let j = i * 43 % objects.len();
        let object = objects[j].as_mut_ptr().cast();
        if i < objects.len() || i % 3 == 0 {
            for _ in 0..2 {
                assert_eq!(init(object, (&raw const service).cast()), 0);
            }
            live[j] = true;
        } else {
            if i % 3 == 1 {
                ctor(object);
            } else {
                assert_eq!(fini(object), 0);
            }
            live[j] = false;
        }
        for (memory, &expected) in objects.iter().zip(&live) {
            assert_eq!(available(memory.as_ptr().cast()), u32::from(expected));
        }
    }
    clear();
    for memory in &objects {
        assert_eq!(available(memory.as_ptr().cast()), 0);
        assert_eq!(*memory, [0xa5; 80]);
    }
}

fn main() {
    let mut reference = table(c"swref");
    let mut rust = table(c"swforce");
    let full = if let Some(dir) = std::env::args_os().nth(1) {
        let dir = std::path::Path::new(&dir);
        for i in (1..=2000).rev().filter(|n| n % 11 != 0) {
            std::fs::write(dir.join(format!("{i}.img")), []).unwrap();
            if i % 2 == 0 {
                std::fs::create_dir(dir.join(i.to_string())).unwrap();
            }
        }
        for bad in [
            "0",
            "2001",
            "+11",
            "011",
            "11.IMG",
            "11.img.img",
            "11x",
            "18446744073709551627",
        ] {
            std::fs::write(dir.join(bad), []).unwrap();
        }
        for table in [&reference, &rust] {
            first_access(table);
            accessor_lifetimes(table);
        }
        // The scan must be immutable after the first query.
        std::fs::create_dir(dir.join("11")).unwrap();
        true
    } else {
        false
    };
    let mut pairs = Vec::new();
    for sig in signatures() {
        let name = sig.name;
        let c = reference
            .remove(name)
            .unwrap_or_else(|| panic!("missing C {name}"));
        let r = rust
            .remove(name)
            .unwrap_or_else(|| panic!("missing Rust {name}"));
        assert_eq!(
            unsafe { CStr::from_ptr(c.reason) },
            unsafe { CStr::from_ptr(r.reason) },
            "{name}"
        );
        pairs.push((sig, c, r));
    }
    assert!(reference.is_empty() && rust.is_empty());
    let mut original = Identities::default();
    let mut port = Identities::default();
    for i in 0usize..256 {
        ENABLED.set([0, -1, 1, 42][i % 4]);
        let input: Arena =
            std::array::from_fn(|j| (1 + i * 317 + j).wrapping_mul(0x7a9a_9fad_cfd4_3fc1) as u64);
        for guarded in [false, true] {
            GUEST.set(if guarded { sp() } else { 0 });
            for (sig, c, r) in &pairs {
                if !full && !matches!(sig.function, "h_aoc_Count" | "h_aoc_List" | "h_ngc_Ctor") {
                    continue;
                }
                let mut data = input;
                let args = arguments(sig, &mut data, i);
                let initial = data;
                let expected = original.invoke(c, sig, args, &mut data, i, true);
                let output = data;
                data = initial;
                let got = port.invoke(r, sig, args, &mut data, i, false);
                assert_eq!(expected, got, "{} trial {i} guarded={guarded}", sig.name);
                assert_eq!(output, data, "{} trial {i} guarded={guarded}", sig.name);
                if sig.function == "h_aoc_Count" {
                    assert_eq!(got.0[0], if full { 1819 } else { 0 });
                }
            }
        }
    }
    if full {
        assert_eq!(
            port.events
                .values()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            3
        );
        println!("152 miscellaneous services matched over 256 ordinary and 256 guarded calls each");
    }
}
