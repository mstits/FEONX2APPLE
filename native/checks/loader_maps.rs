//! Compare the pinned loader against the Rust mapping layer in one process.
//! The private synthetic mappings are read as data, never executed.
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;
include!("../loader_abi.rs");
#[path = "../loader_maps.rs"]
mod maps;

use std::{env, fs, process::Command, slice};

const PG: usize = 0x4000;
const N: usize = 4;
const TRIALS: usize = 208;
const ARM_START: u32 = 0x0040_0000;
const ARM_END: usize = 0x0800_0000;

unsafe extern "C" {
    static mut ref_mod: *mut Module;
    static mut ref_nmod: i32;
    fn dm_module_dir() -> Text;
    fn create_keys();
    fn install_key_page(m: *mut Module);
    fn jit_layout_init();
    fn mod_span_init(n: i32);
    fn map_image(m: *mut Module, dir: Text);
    fn dm_modules_teardown();
    fn ref_jit_layout_base() -> *mut u8;
    fn ref_jit_serve_dir() -> Text;
    fn ref_mod_rtld_slot(page: *mut usize) -> *mut u8;
    fn dm_jit_layout_base() -> *mut u8;
    fn dm_jit_serve_dir() -> Text;
    fn dm_mod_rtld_slot(page: *mut usize) -> *mut u8;
    fn mmap(addr: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn munmap(addr: Ptr, len: usize) -> i32;
    fn vsnprintf(dst: *mut c_char, len: usize, fmt: Text, ap: Ptr) -> i32;
    fn _exit(status: i32) -> !;
    static mach_task_self_: u32;
    fn mach_vm_region(
        task: u32,
        address: *mut usize,
        size: *mut usize,
        flavor: i32,
        info: *mut i32,
        count: *mut u32,
        object: *mut u32,
    ) -> i32;
    fn mach_port_deallocate(task: u32, object: u32) -> i32;
}

// The mapping callbacks and all tests run on the main thread.
static mut GAME: profile::Game = unsafe { std::mem::zeroed() };
static mut BSS_COUNT: usize = 0;
static mut REGISTERED: usize = 0;
static mut EXPECTED: &str = "";
#[unsafe(no_mangle)]
static mut g_is_arm32: i32 = 0;
#[unsafe(export_name = "g_guest32_base")]
static mut GUEST: *mut u8 = ptr::null_mut();

#[unsafe(no_mangle)]
extern "C" fn dm_game_cur() -> *const profile::Game {
    &raw const GAME
}

// Darwin passes the variadic arguments on the incoming stack.
core::arch::global_asm!(".globl _dm_log","_dm_log:","mov x1, sp","b {log}",log=sym check_log);
unsafe extern "C" fn check_log(format: Text, args: Ptr) {
    unsafe {
        if !CStr::from_ptr(format)
            .to_bytes()
            .windows(5)
            .any(|w| w == b"FATAL")
        {
            return;
        }
        let mut buf = [0; 512];
        vsnprintf(buf.as_mut_ptr(), buf.len(), format, args);
        let line = CStr::from_ptr(buf.as_ptr()).to_string_lossy();
        let expected = EXPECTED;
        if !expected.is_empty() && line.contains(expected) {
            _exit(77)
        }
        eprintln!("{line}");
        _exit(78)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_guest_file_map_bss(name: Text, base: Ptr, len: usize) -> i32 {
    unsafe {
        assert_ne!(*name, 0);
        assert_eq!(len, PG);
        assert_eq!(*base.cast::<u8>(), 0);
        BSS_COUNT += 1;
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_runtime_init() {
    unsafe {
        GUEST = mmap(ptr::null_mut(), ARM_END, 0, 0x1002, -1, 0).cast();
        assert_ne!(GUEST.addr(), usize::MAX);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_register_module(d: *mut Arm32Desc) {
    unsafe {
        assert!((*d).guest_base >= ARM_START && !(*d).tr_off.is_null() && !(*d).tr_base.is_null());
        REGISTERED += 1;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_teardown() {
    unsafe {
        if !GUEST.is_null() {
            assert_eq!(munmap(GUEST.cast(), ARM_END), 0)
        }
        GUEST = ptr::null_mut();
        g_is_arm32 = 0;
    }
}

fn permissions(p: *const u8) -> i32 {
    let (mut addr, mut size, mut port) = (p.addr(), 0, 0);
    let mut info = [0; 16];
    let mut count = info.len() as u32;
    // SAFETY: VM_REGION_BASIC_INFO_64 starts with current page permissions.
    // Mach accepts an address even after the mapping has been released.
    unsafe {
        let status = mach_vm_region(
            mach_task_self_,
            &mut addr,
            &mut size,
            9,
            info.as_mut_ptr(),
            &mut count,
            &mut port,
        );
        if port != 0 {
            assert_eq!(mach_port_deallocate(mach_task_self_, port), 0)
        }
        if status != 0 || addr > p.addr() {
            -1
        } else {
            info[0]
        }
    }
}

#[derive(Copy, Clone, Debug)]
enum Side {
    Reference,
    Rust,
}
const SIDES: [Side; 2] = [Side::Reference, Side::Rust];
impl Side {
    unsafe fn begin(self, mods: *mut Module, startup: usize, count: usize) {
        unsafe {
            BSS_COUNT = 0;
            REGISTERED = 0;
            match self {
                Self::Rust => {
                    g_mod = mods;
                    maps::jit_layout_init();
                    maps::mod_span_init(startup as i32);
                }
                Self::Reference => {
                    ref_mod = mods;
                    ref_nmod = count as i32;
                    jit_layout_init();
                    mod_span_init(startup as i32);
                }
            }
        }
    }
    unsafe fn map(self, m: *mut Module) {
        unsafe {
            match self {
                Self::Rust => maps::map_image(m, (*m).dir),
                Self::Reference => map_image(m, (*m).dir),
            }
        }
    }
    fn layout(self, page: &mut usize) -> (*mut u8, *mut u8) {
        unsafe {
            match self {
                Self::Rust => (dm_mod_rtld_slot(page), dm_jit_layout_base()),
                Self::Reference => (ref_mod_rtld_slot(page), ref_jit_layout_base()),
            }
        }
    }
    unsafe fn finish(self, count: usize) {
        unsafe {
            match self {
                Self::Rust => {
                    for i in 0..count {
                        maps::unmap_image(g_mod.add(i))
                    }
                    maps::teardown_spans();
                    free(g_mod.cast());
                    g_mod = ptr::null_mut();
                    arm32_teardown();
                }
                Self::Reference => {
                    // The pinned loader leaves its ARM index unclaimed.
                    for i in 0..count {
                        free((*ref_mod.add(i)).tr_off.cast())
                    }
                    dm_modules_teardown();
                }
            }
        }
        let mut page = 99;
        let (rtld, jit) = self.layout(&mut page);
        assert!(rtld.is_null() && jit.is_null() && page == 99);
    }
}

fn allocate(n: usize) -> *mut Module {
    // SAFETY: zero is valid for the initial C descriptor. The selected
    // teardown path owns the array and frees it after each session.
    let mods = unsafe { calloc(n, size_of::<Module>()).cast::<Module>() };
    assert!(!mods.is_null());
    mods
}

fn prepare(m: &mut Module, i: usize, seed: usize) -> Vec<u8> {
    let v = seed * 17 + i;
    let name = format!("image{i}");
    for (slot, b) in m.name.iter_mut().zip(name.bytes()) {
        *slot = b as c_char
    }
    m.dir = unsafe { dm_module_dir() };
    m.text_end = PG - v % 255;
    m.nro = i32::from(i == N - 1);
    m.key_page_off = 3 * PG;
    m.key_page_size = PG;
    let fragment = if v % 19 == 1 {
        0
    } else {
        v * 8191 % (2 * PG + 1)
    };
    let len = if v & 1 == 1 {
        m.patch_off = -(((2 + v % 3) * PG) as i64);
        m.file_image_len = 2 * PG;
        if v & 2 != 0 {
            m.back_len = PG;
            m.back_off = 4 * PG;
        }
        m.image_size = 4 * PG + m.back_len;
        2 * PG + fragment + m.back_len
    } else {
        m.patch_off = (4 * PG) as i64;
        4 * PG + fragment
    };
    let contents: Vec<u8> = (0..len)
        .map(|k| (k * 101 + v * 37 + k / 4096) as u8)
        .collect();
    m.n_alias_cut = 1 + (v % 32) as i32;
    for j in 0..m.n_alias_cut as usize {
        let alias = &mut m.alias_cut[j];
        let off = j * 64 + v % 32;
        let n = (v + j) % 16 + 1;
        alias.off = off;
        alias.len = n as u8;
        alias.cut[..n].copy_from_slice(&contents[off..off + n]);
        alias.orig[..n].fill((0xa0 + j) as u8);
    }
    fs::write(format!("{name}.patched.bin"), &contents).unwrap();
    contents
}

fn prefix(m: &Module) -> usize {
    m.patch_off.min(0).unsigned_abs() as usize
}

unsafe fn equal(start: *const u8, expected: &[u8]) {
    // SAFETY: callers supply a checked subrange of a currently live image.
    if !expected.is_empty() {
        assert_eq!(
            unsafe { slice::from_raw_parts(start, expected.len()) },
            expected
        )
    }
}

fn trial(seed: usize, serve: bool) {
    // SAFETY: descriptors contain only numbers, nulls and a borrowed
    // module directory. Each side receives a fresh copy in its own array.
    let mut template: [Module; N] = unsafe { std::mem::zeroed() };
    let contents: [Vec<u8>; N] = std::array::from_fn(|i| prepare(&mut template[i], i, seed));
    let variant = seed % 6;
    unsafe {
        GAME.mem_39bit = i32::from(variant == 1);
        env::set_var(
            "DM_KEEP_ALIAS_CUTS",
            match variant {
                2 => "yes",
                0 => "",
                _ => "0",
            },
        );
        env::set_var(
            "DM_ALIAS_SIZE",
            match variant {
                3 => "0x10000000",
                4 => "0x1000000000",
                _ => "",
            },
        );
    }
    if serve {
        let m = &template[0];
        let pre = prefix(m);
        let span = if pre != 0 {
            m.image_size
        } else {
            contents[0].len().next_multiple_of(PG)
        };
        fs::write("jit.tsv",format!("# fixture\nlayout\t0x4000\t0x8000\t10000\nmod\timage0\t20000\t{span:x}\t{pre:x}\nreq\t0\nmod\timage1\t0\t0\t0\n")).unwrap();
    }
    let startup = if seed.is_multiple_of(5) { 1 } else { N - 1 };
    for side in SIDES {
        let mods = allocate(N);
        unsafe {
            ptr::copy_nonoverlapping(template.as_ptr(), mods, N);
            side.begin(mods, startup, N);
            let mut pg = 0;
            let (rtld, jit) = side.layout(&mut pg);
            assert_eq!(!jit.is_null(), serve);
            assert_eq!(!rtld.is_null(), startup > usize::from(serve));
            if !rtld.is_null() {
                assert_eq!(pg, PG);
                assert_eq!(permissions(rtld), 0);
                assert_eq!(permissions(rtld.add(3 * PG)), 0);
            }
            let mut next = rtld.wrapping_add(4 * PG);
            let mut bss = 0;
            for (i, expected) in contents.iter().enumerate() {
                side.map(mods.add(i));
                let m = &*mods.add(i);
                let pre = prefix(m);
                let base = m.base;
                if serve && i == 0 {
                    assert_eq!(base, jit.add(0x20000));
                    assert!(m.span_slot.is_null());
                } else if i < startup {
                    assert_eq!(m.span_slot, next);
                    assert_eq!(base, next.add(pre));
                    assert_eq!(m.span_len, pre + m.size);
                    next = next.add(m.span_len);
                    assert_eq!(permissions(next), 0);
                    next = next.add(PG);
                } else {
                    assert!(m.span_slot.is_null())
                }
                assert_eq!(permissions(base), 5);
                assert_eq!(permissions(base.add(PG)), 3);
                assert_eq!(permissions(base.add(3 * PG)), 1);
                equal(base.add(PG), &expected[PG..2 * PG]);
                for alias in &m.alias_cut[..m.n_alias_cut as usize] {
                    let data = if variant == 0 || variant >= 4 {
                        &alias.orig
                    } else {
                        &alias.cut
                    };
                    equal(base.add(alias.off), &data[..alias.len as usize]);
                }
                if pre != 0 {
                    let bytes = expected.len() - m.file_image_len - m.back_len;
                    assert_eq!(m.patch_len, bytes.next_multiple_of(PG));
                    assert_eq!(m.size, m.image_size);
                    equal(base.sub(pre), &expected[2 * PG..2 * PG + bytes]);
                    assert_eq!(*base.add(2 * PG), 0);
                    if bytes != 0 {
                        assert_eq!(permissions(base.sub(pre)), 5)
                    }
                    if pre > m.patch_len {
                        assert_eq!(permissions(base.sub(pre - m.patch_len)), 0)
                    }
                    if m.back_len != 0 {
                        assert_eq!(permissions(base.add(m.back_off)), 5);
                        equal(base.add(m.back_off), &expected[expected.len() - PG..]);
                    }
                    bss += usize::from(m.nro == 0);
                } else {
                    assert_eq!(m.size, expected.len().next_multiple_of(PG));
                    if expected.len() > 4 * PG {
                        assert_eq!(permissions(base.add(4 * PG)), 5);
                        equal(base.add(4 * PG), &expected[4 * PG..]);
                    }
                }
            }
            assert!(BSS_COUNT == bss);
            let independent = (*mods.add(N - 1)).base;
            side.finish(N);
            assert_eq!(permissions(independent), -1);
            if !rtld.is_null() {
                assert_eq!(permissions(rtld), -1)
            }
            if !jit.is_null() {
                assert_eq!(permissions(jit), -1)
            }
        }
    }
}

const ARM_ERRORS: [&str; 14] = [
    "short tr.idx",
    "magic/version",
    "magic/version",
    "invalid ARM index",
    "invalid ARM index",
    "invalid ARM index",
    "invalid Thumb index size",
    "invalid Thumb index size",
    "bad Thumb index entry",
    "bad Thumb index entry",
    "bad Thumb index entry",
    "bad Thumb index entry",
    "bad Thumb index entry",
    "modules exceed",
];

fn arm_trial(seed: usize, fault: usize, side: Side) {
    let raw = [seed as u8; 1024];
    let code_size = 256 + seed * 1543 % 32000;
    let code = vec![(seed + 1) as u8; code_size];
    fs::write("arm.bin", raw).unwrap();
    fs::write("arm.tr.bin", &code).unwrap();
    let text = 4 * (8 + seed as u32 % 63);
    let pairs = if fault == 0 { seed as u32 % 9 } else { 2 };
    let mut index = vec![0x32335241u32, 1, text, code_size as u32];
    index.extend((0..text).step_by(4));
    for i in 0..pairs {
        index.extend([2 * i + 1, 4 * i])
    }
    let end = index.len();
    let mut bytes = end * 4;
    match fault {
        0 => (),
        1 => bytes = 15,
        2 => index[0] = 0,
        3 => index[1] = 2,
        4 => index[2] += 1,
        5 => index[2] = 0x100000,
        6 => index[3] += 1,
        7 => bytes -= 1,
        8 => index[2] = 4,
        9 => index[end - 2] = 2,
        10 => index[end - 2] = text + 1,
        11 => index[end - 2] = 1,
        12 => index[end - 1] = 3,
        13 => index[end - 1] = 0x100000,
        14 => (),
        _ => unreachable!(),
    }
    let data: Vec<_> = index.into_iter().flat_map(u32::to_le_bytes).collect();
    fs::write("arm.tr.idx", &data[..bytes]).unwrap();
    // SAFETY: these data and index checks run after the descriptor was
    // registered by map_image. A malformed case must fail before this point.
    unsafe {
        let m = allocate(1);
        strlcpy((*m).name.as_mut_ptr(), c"arm".as_ptr(), 16);
        (*m).dir = dm_module_dir();
        (*m).is_arm32 = 1;
        (*m).image_size = if fault == 14 {
            ARM_END
        } else {
            0x4000 + 4096 * seed
        };
        side.begin(m, 0, 1);
        side.map(m);
        assert_eq!(fault, 0);
        assert!(REGISTERED == 1);
        assert_eq!((*m).guest_base32, ARM_START);
        assert_eq!((*m).size, (*m).image_size.next_multiple_of(0x10000));
        assert_eq!((*m).tr_map_size, PG + code_size.next_multiple_of(PG));
        let map = (*m).tr_map;
        assert_eq!(permissions((*m).base), 3);
        assert_eq!(permissions(map), 1);
        assert_eq!(permissions(map.add(PG)), 5);
        assert_eq!(*map.cast::<u32>(), ARM_START);
        equal((*m).base, &raw);
        equal(map.add(PG), &code);
        equal((*m).tr_off.cast(), &data[16..]);
        let d = &(*m).arm32_desc;
        assert_eq!(d.thumb_count, pairs);
        assert_eq!(d.text_size, text);
        assert_eq!(d.tr_base, map.add(PG));
        assert_eq!(d.tr_off, (*m).tr_off);
        side.finish(1);
        assert_eq!(permissions(map), -1);
    }
}

const IMAGE_ERRORS: [&str; 12] = [
    "open ./image0.patched.bin",
    "shorter than FILE_IMAGE_LEN",
    "does not fit",
    "does not hold the bytes",
    "does not hold the bytes",
    "DM_ALIAS_SIZE",
    "DM_ALIAS_SIZE",
    "no ./jit.tsv",
    "no layout",
    "no layout",
    "rebuild the image",
    "rebuild the image",
];

fn malformed(i: usize, side: Side) -> ! {
    // SAFETY: every invalid image is checked in a fresh single-threaded
    // subprocess. The logger terminates only on the expected diagnostic.
    unsafe {
        let mut m: Module = std::mem::zeroed();
        prepare(&mut m, 0, 3);
        GAME.mem_39bit = 0;
        env::remove_var("DM_ALIAS_SIZE");
        env::remove_var("DM_KEEP_ALIAS_CUTS");
        match i {
            0 => fs::remove_file("image0.patched.bin").unwrap(),
            1 => fs::OpenOptions::new()
                .write(true)
                .open("image0.patched.bin")
                .unwrap()
                .set_len(PG as u64)
                .unwrap(),
            2 => m.patch_off = -(PG as i64),
            3 => m.alias_cut[0].cut[0] ^= 1,
            4 => m.alias_cut[0].off = m.text_end + 1,
            5 => env::set_var("DM_ALIAS_SIZE", "0x4000"),
            6 => env::set_var("DM_ALIAS_SIZE", "0x10000001"),
            7 => {
                if let Err(e) = fs::remove_file("jit.tsv") {
                    assert_eq!(e.kind(), std::io::ErrorKind::NotFound)
                }
            }
            _ => {
                let mut layout = String::new();
                if i != 8 {
                    layout.push_str("layout\t4000\t0\t10000\n")
                }
                if i != 9 {
                    let image = m.image_size + usize::from(i == 10) * PG;
                    let pre = prefix(&m) + usize::from(i == 11) * PG;
                    layout.push_str(&format!("mod\timage0\t20000\t{image:x}\t{pre:x}\n"));
                }
                fs::write("jit.tsv", layout).unwrap();
            }
        }
        side.begin(&mut m, 1, 1);
        side.map(&mut m);
        _exit(79)
    }
}

// A fresh process lets both loaders take the real fatal path. Only a
// matching diagnostic earns exit 77. Crashes and accidental success fail.
fn expect_error(kind: &str, i: usize) {
    for side in SIDES {
        let status = Command::new(env::current_exe().unwrap())
            .args([kind, &i.to_string(), &format!("{side:?}")])
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(77), "{kind} case {i}, {side:?}");
    }
}

fn main() {
    let serve = env::var_os("DM_JIT_SERVE").is_some();
    // SAFETY: dm_module_dir returns the pinned loader's writable 1024-byte
    // module directory. Its address identifies borrowed paths at teardown.
    unsafe {
        strlcpy(dm_module_dir().cast_mut(), c".".as_ptr(), 1024);
        create_keys();
        let (r, c) = (ref_jit_serve_dir(), dm_jit_serve_dir());
        assert_eq!(!r.is_null(), serve);
        assert_eq!(!c.is_null(), serve);
        if serve {
            assert_eq!(CStr::from_ptr(r), CStr::from_ptr(c))
        }
    }
    let args: Vec<_> = env::args().skip(1).collect();
    if let [kind, index, name] = args.as_slice() {
        let i = index.parse::<usize>().unwrap();
        let side = match name.as_str() {
            "Reference" => Side::Reference,
            "Rust" => Side::Rust,
            _ => unreachable!(),
        };
        if kind == "arm" {
            unsafe { EXPECTED = ARM_ERRORS[i - 1] }
            arm_trial(42, i, side);
        } else {
            assert_eq!(kind, "image");
            unsafe { EXPECTED = IMAGE_ERRORS[i] }
            malformed(i, side);
        }
        panic!("invalid image accepted");
    }
    assert!(args.is_empty());
    for i in 0..TRIALS {
        trial(i, serve)
    }
    if !serve {
        for seed in 0..TRIALS {
            for side in SIDES {
                arm_trial(seed, 0, side)
            }
        }
        for i in 1..=ARM_ERRORS.len() {
            expect_error("arm", i)
        }
        println!("Loader mappings matched {TRIALS} ARM32 trials and 14 invalid inputs");
    }
    let errors = if serve { 7..12 } else { 0..7 };
    let len = errors.len();
    for i in errors {
        expect_error("image", i)
    }
    let mode = if serve { "JIT slots" } else { "standalone" };
    println!(
        "Loader mappings matched {TRIALS} startup layouts ({mode}), guard pages, teardown and {len} errors"
    );
}
