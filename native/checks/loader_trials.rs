//! Mapped synthetic ELF images. Guest bytes are never called.
#![cfg_attr(loader_asan, feature(sanitize))]
include!("loader_records.rs");
mod loader_arm32;
mod loader_layout;
#[cfg(reference)]
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;
use std::{
    ffi::CString,
    fmt::Write as _,
    fs,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    thread,
};

unsafe extern "C" {
    fn load_modules(dir: Text, names: *mut Text, n: i32);
    fn dm_module_dir() -> Text;
    fn run_module_inits();
    fn dm_game_imports(prefix: Text) -> i32;
    fn module_of(p: *const u8) -> *mut Module;
    fn module_sym(m: *mut Module, name: Text) -> *mut u8;
    fn guest_sym(name: Text) -> *mut u8;
    fn guest_lookup_symbol(name: Text) -> *mut u8;
    fn guest_next_sym(caller: *const u8, name: Text) -> *mut u8;
    fn guest_module_sym(base: usize, name: Text) -> *mut u8;
    fn nro_find(id: *const u8) -> *mut Module;
    fn nro_refused(id: *const u8) -> i32;
    fn nro_load(m: *mut Module);
    fn nro_unload(m: *mut Module);
    fn nro_load_alone(m: *mut Module);
    fn nro_unload_alone(m: *mut Module);
    fn mmap(addr: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn munmap(addr: Ptr, len: usize) -> i32;
}

#[unsafe(no_mangle)]
static mut g_flag: [i32; 6] = [0; 6];
#[unsafe(no_mangle)]
static mut g_is_arm32: i32 = 0;
#[unsafe(no_mangle)]
static mut g_guest32_base: *mut u8 = ptr::null_mut();

// Only the main test thread invokes the loader callbacks below. The symbol
// observer starts after startup and joins before any module is freed.
static mut GAME: profile::Game = unsafe { std::mem::zeroed() };
static mut INIT_ADDR: u32 = 0;
static mut DESC: *mut Descriptor = ptr::null_mut();
static mut SEALED: u32 = 0;
static mut DEACTIVATED: u32 = 0;
static mut FORCED: u32 = 0;
static mut ALIASED: u32 = 0;
static mut RESOLVED: u32 = 0;
static mut FAILURE: usize = 0;

#[derive(Clone, Copy, Default)]
struct Gates {
    count: usize,
    ret: u64,
    original: u64,
    kind: [u8; 16],
    arg: i32,
}
static mut GATES: Gates = Gates {
    count: 0,
    ret: 0,
    original: 0,
    kind: [0; 16],
    arg: 0,
};
fn reset_gates() {
    unsafe { GATES = Gates::default() }
}
#[unsafe(no_mangle)]
extern "C" fn dm_game_cur() -> *const profile::Game {
    &raw const GAME
}
#[unsafe(no_mangle)]
unsafe extern "C" fn gate_register(ret: u64, kind: Text, arg: i32, original: u64) {
    unsafe {
        let bytes = CStr::from_ptr(kind).to_bytes();
        let mut next = Gates {
            ret,
            arg,
            original,
            count: GATES.count + 1,
            ..Gates::default()
        };
        let n = bytes.len().min(15);
        next.kind[..n].copy_from_slice(&bytes[..n]);
        GATES = next;
    }
}
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    static mut T: u64 = 0;
    unsafe {
        T += 120000;
        T
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_exl_sync_all() {
    std::process::abort()
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_file_map_bss(_: Text, _: Ptr, _: usize) -> i32 {
    0
}
const GUEST_BYTES: usize = 0x800000;
const HOST_ENTRY: u32 = 0x08000004;
#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_runtime_init() {
    unsafe {
        g_guest32_base = mmap(ptr::null_mut(), GUEST_BYTES, 0, 0x1002, -1, 0).cast();
        assert!(g_guest32_base.addr() != usize::MAX);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_teardown() {
    unsafe {
        if !g_guest32_base.is_null() {
            assert_eq!(munmap(g_guest32_base.cast(), GUEST_BYTES), 0)
        }
        DESC = ptr::null_mut();
        g_guest32_base = ptr::null_mut();
        g_is_arm32 = 0;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_register_module(d: *mut Descriptor) {
    unsafe { DESC = d }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_call(addr: u32, a: u32, b: u32, c: u32, d: u32) -> u32 {
    assert_eq!(a | b | c | d, 0);
    unsafe { INIT_ADDR = addr }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_hle_is_forced(name: Text) -> i32 {
    i32::from(unsafe { CStr::from_ptr(name) } == c"forced")
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_hle_implements(name: Text) -> i32 {
    unsafe { hle_implements(name) }
}
#[unsafe(no_mangle)]
extern "C" fn arm32_hle_register(_: Text) -> u32 {
    HOST_ENTRY
}
#[unsafe(no_mangle)]
unsafe extern "C" fn svc_nro_deactivate(m: *mut Module) -> i32 {
    unsafe {
        assert!((*m).loaded.load(SeqCst) != 0);
        if FAILURE == 5 {
            return 0;
        }
        (*m).loaded.store(0, SeqCst);
        DEACTIVATED += 1;
        1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hlecount_seal() {
    unsafe { SEALED += 1 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hlecount_wrap(kind: Text, name: Text, f: Ptr) -> Ptr {
    unsafe {
        if CStr::from_ptr(kind) == c"FORCE" {
            assert_eq!(CStr::from_ptr(name), c"forced");
            FORCED += 1;
        } else {
            assert_eq!(CStr::from_ptr(kind), c"ALIAS");
            assert_eq!(CStr::from_ptr(name), c"alias");
            ALIASED += 1;
        }
    }
    f
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_implements(name: Text) -> i32 {
    i32::from(unsafe { CStr::from_ptr(name) } == c"host")
}
#[unsafe(no_mangle)]
unsafe extern "C" fn resolve_import(_: *mut Module, name: Text) -> u64 {
    unsafe {
        RESOLVED += 1;
        if hle_implements(name) != 0 {
            0x20000000
        } else {
            0x10000000
        }
    }
}
extern "C" fn target() {}
// As in registration.h, the loader walks the whole section as entries.
// Keep ASan redzones out of the table while instrumenting all callbacks.
#[used]
#[cfg_attr(loader_asan, sanitize(address = "off"))]
#[unsafe(link_section = "__DATA,swforce")]
static REPLACEMENTS: [Entry; 4] = [
    Entry::direct(c"forced", target, c"synthetic direct"),
    Entry::alias(c"alias", c"shared", c"synthetic alias"),
    Entry::alias(c"missingAlias", c"noSuchSymbol", c"unbound alias"),
    Entry::direct(c"unprobed", target, c"optional probe"),
];

fn load(names: &[&str], count: usize) {
    let owned: Vec<_> = names
        .iter()
        .map(|name| CString::new(*name).unwrap())
        .collect();
    let mut table: Vec<_> = owned.iter().map(|name| name.as_ptr()).collect();
    assert!(count <= table.len());
    // SAFETY: the loader copies the path components before returning.
    unsafe { load_modules(c".".as_ptr(), table.as_mut_ptr(), count as i32) }
}
fn put<const N: usize>(image: &mut [u8], offset: usize, word: [u8; N]) {
    image[offset..offset + N].copy_from_slice(&word)
}
fn word(image: &mut [u8], offset: usize, value: u32) {
    put(image, offset, value.to_le_bytes())
}
fn wide(image: &mut [u8], offset: usize, value: u64) {
    put(image, offset, value.to_le_bytes())
}
fn dynamic(image: &mut [u8], rows: &[(u64, u64)]) {
    for (i, &(tag, val)) in rows.iter().enumerate() {
        wide(image, 0x100 + 16 * i, tag);
        wide(image, 0x108 + 16 * i, val);
    }
}

const DATA: usize = 0x8000;
const RELOC: usize = 0x4800;
const SYMBOLS: [&str; 14] = [
    "",
    "shared",
    "shared",
    "forced",
    "alias",
    "weak",
    "host",
    "late",
    "private",
    "_ZN2nn2ro6detail36g_pLookupGlobalManualFunctionPointerE",
    "missingAlias",
    "pluginOnly",
    "standalone",
    "late",
];

fn make_module(name: &str, seed: usize, index: usize, failure: usize) {
    let header = format!(
        "# TEXT_END\t3000\n# RO_OFF\t4000\n# DATA_OFF\t8000\n\
        # PATCH_OFF\t10000\n# KEY_PAGE_OFF\tc000\n# KEY_PAGE_SIZE\t4000\n\
        # KEY_K18_IDX\t{seed}\n# KEY_KTLS_IDX\t{}\n# KEY_KTLR_IDX\t{}\n# KEY_KGATE_IDX\t{}\n",
        seed + 1,
        seed + 2,
        seed + 3
    );
    fs::write(format!("{name}.fixups.tsv"), header).unwrap();
    let plugin = index >= 2;
    let mut image = vec![0u8; 0x14000];
    word(&mut image, 4, 0x40);
    put(
        &mut image,
        0x40,
        if failure == 2 { *b"NONE" } else { *b"MOD0" },
    );
    word(&mut image, 0x44, 0xc0);
    word(&mut image, 0x4c, 0x9d00 + seed as u32 - 0x40);
    word(&mut image, 0x30, if failure == 3 { 0x7ff8 } else { 0x8000 });
    word(&mut image, 0x34, 0x1000);
    let strings = 0x4200 + SYMBOLS.len() * 24;
    let mut pos = strings;
    for (i, &symbol) in SYMBOLS.iter().enumerate() {
        let weak = matches!(i, 5 | 6) || (i == 11 && !(plugin && failure == 7));
        let local = (i == 1 && (seed & 1 != 0 || index == 1)) || i == 8;
        let defined = i != 0 && !weak && i != 11 && (plugin || !matches!(i, 7 | 13));
        let value = if i == 9 {
            DATA + 0x100
        } else {
            0x800 + 8 * (seed + i + index * 300)
        };
        let off = 0x4200 + i * 24;
        word(&mut image, off, (pos - strings) as u32);
        image[off + 4] = if weak {
            32
        } else if local {
            0
        } else {
            16
        };
        image[off + 5] = if i == 1 && seed & 2 != 0 { 2 } else { 0 };
        image[off + 6] = u8::from(defined);
        wide(&mut image, off + 8, value as u64);
        image[pos..pos + symbol.len()].copy_from_slice(symbol.as_bytes());
        pos += symbol.len() + 1;
        // ELF64 RELATIVE, JUMP_SLOT, ABS64 and GLOB_DAT respectively.
        let kind = match i {
            0 => 1027,
            13 => 1026,
            _ if !(seed + i).is_multiple_of(2) => 257,
            _ => 1025,
        };
        let r = RELOC + 24 * i;
        wide(&mut image, r, (DATA + 8 * i) as u64);
        wide(&mut image, r + 8, (i as u64) << 32 | kind);
        wide(&mut image, r + 16, ((seed % 29) as i64 - 15) as u64);
    }
    let n = seed as u32;
    let bitmap =
        (u64::from(n.wrapping_mul(0x9e3779b9)) << 32) | u64::from(n.wrapping_mul(0x7fc823a7)) | 1;
    wide(&mut image, 0x4c00, if failure == 8 { 3 } else { 0x8200 });
    wide(&mut image, 0x4c08, bitmap);
    wide(&mut image, 0x4c10, 0x8000000000000003);
    for i in 0..127 {
        wide(&mut image, DATA + 0x200 + i * 8, (seed + i) as u64)
    }
    dynamic(
        &mut image,
        &[
            (6, 0x4200),
            (5, strings as u64),
            (7, RELOC as u64),
            (8, 13 * 24),
            (23, (RELOC + 13 * 24) as u64),
            (2, 24),
            (36, 0x4c00),
            (35, 24),
            (12, 0),
            (13, 0x640),
            (25, 0x8f00),
            (27, (seed % 7 * 8) as u64),
            (0, 0),
        ],
    );
    fs::write(format!("{name}.patched.bin"), image).unwrap();
}
fn id_bytes(id: usize, seed: usize) -> [u8; 32] {
    std::array::from_fn(|i| (id + i + seed) as u8)
}
fn manifest(seed: usize, failure: usize) {
    let mut text = String::from("# synthetic\n\n");
    if failure == 9 {
        text.push_str("wrong length\n")
    }
    for (id, name) in (0..18)
        .map(|v| (v, "refused"))
        .chain([(50, "alpha"), (51, "beta")])
    {
        write!(text, "{name} ").unwrap();
        for byte in id_bytes(id, seed) {
            write!(text, "{byte:02x}").unwrap()
        }
        writeln!(text, " {}", 0x1000 + seed).unwrap();
    }
    fs::write("nro.tsv", text).unwrap();
}

unsafe fn verify_relr(m: *mut Module, seed: usize) {
    // SAFETY: the initialized data region contains 127 aligned RELR sites.
    unsafe {
        let base = (*m).base;
        let bitmap = base.add(0x4c00).cast::<u64>();
        let sites = base.add(DATA + 0x200).cast::<usize>();
        for i in 0..127 {
            let relative =
                i == 0 || ((*bitmap.add(1 + (i - 1) / 63) >> (1 + (i - 1) % 63)) & 1) != 0;
            assert_eq!(
                *sites.add(i),
                seed + i + if relative { base.addr() } else { 0 }
            );
        }
    }
}

// The module array remains stable until the reader joins. The writer may
// change the activated order between any two symbol queries.
static READER_STARTED: AtomicBool = AtomicBool::new(false);
static READER_STOP: AtomicBool = AtomicBool::new(false);
fn watch_modules() {
    unsafe {
        let a = g_mod.add(2);
        let b = g_mod.add(3);
        let late_a = module_sym(a, c"late".as_ptr());
        let late_b = module_sym(b, c"late".as_ptr());
        let shared = module_sym(g_mod, c"shared".as_ptr());
        loop {
            let late = guest_sym(c"late".as_ptr());
            assert!(late.is_null() || late == late_a || late == late_b);
            let late = guest_next_sym((*g_mod.add(1)).base, c"late".as_ptr());
            assert!(late.is_null() || late == late_a || late == late_b);
            let late = guest_module_sym((*a).base.addr(), c"late".as_ptr());
            assert!(late.is_null() || late == late_a);
            assert_eq!(guest_sym(c"shared".as_ptr()), shared);
            assert_eq!(module_of(late_b), b);
            READER_STARTED.store(true, SeqCst);
            if READER_STOP.load(SeqCst) {
                break;
            }
        }
    }
}

fn activation(seed: usize, failure: usize) {
    let names = ["main", "mods/companion", "alpha", "beta"];
    for (i, name) in names.iter().enumerate() {
        make_module(name, seed, i, failure)
    }
    manifest(seed, failure);
    // SAFETY: the fixture owns each complete load/teardown cycle. The
    // observer only looks up symbols via the loader's synchronized calls.
    unsafe {
        let before = SEALED;
        g_flag[4] = i32::from(seed.is_multiple_of(5));
        g_flag[5] = i32::from(seed.is_multiple_of(3));
        load(&names, if failure == 1 { 0 } else { 2 });
        assert!(SEALED == before + 1 && g_nmod == 4);
        assert_eq!(CStr::from_ptr(dm_module_dir()), c".");
        let main = g_mod;
        let other = main.add(1);
        let a = main.add(2 + (seed & 1));
        let b = main.add(3 - (seed & 1));
        assert_eq!(CStr::from_ptr((*other).dir), c"mods");
        assert_eq!(CStr::from_ptr((*other).name.as_ptr()), c"companion");
        assert!(
            (*main).base < (*other).base
                && (*a).loaded.load(SeqCst) == 0
                && (*b).loaded.load(SeqCst) == 0
        );
        assert!((*a).pristine.is_null() && (*b).pristine.is_null());
        assert_eq!((*a).nro_size as usize, 4096 + seed);
        assert_eq!(nro_find((*a).sha.as_ptr()), a);
        assert_eq!(nro_find((*b).sha.as_ptr()), b);
        for i in 0..18 {
            let id = id_bytes(i, seed);
            assert_eq!(nro_refused(id.as_ptr()), i32::from(i < 16));
            assert!(nro_find(id.as_ptr()).is_null());
        }
        for name in [c"plug", c"late"] {
            assert_ne!(dm_game_imports(name.as_ptr()), 0)
        }
        assert_eq!(dm_game_imports(c"shared".as_ptr()), 0);
        let shared = guest_sym(c"shared".as_ptr());
        assert_eq!(shared, module_sym(main, c"shared".as_ptr()));
        assert_eq!(
            guest_next_sym((*main).base, c"shared".as_ptr()),
            (*other).base.add((*(*other).symtab.add(2)).value)
        );
        for caller in [(*b).base, ptr::null_mut()] {
            assert!(guest_next_sym(caller, c"shared".as_ptr()).is_null());
        }
        assert!(guest_module_sym((*a).base.addr(), c"late".as_ptr()).is_null());
        assert!(guest_sym(c"late".as_ptr()).is_null());
        assert_eq!(guest_lookup_symbol(c"forced".as_ptr()), target as *mut u8);
        assert!(guest_lookup_symbol(c"unprobed".as_ptr()).is_null());
        assert_eq!(guest_lookup_symbol(c"alias".as_ptr()), shared);
        assert_eq!(
            guest_lookup_symbol(c"missingAlias".as_ptr()),
            guest_sym(c"missingAlias".as_ptr())
        );
        let add = (seed % 29).wrapping_sub(15);
        let plus = |value: usize| value.wrapping_add(add);
        for m in [main, other] {
            let end = (*m).base.add((*m).size);
            assert_eq!(module_of(end.sub(1)), m);
            assert_ne!(module_of(end), m);
            assert_eq!((*m).nsym as usize, SYMBOLS.len());
            assert_eq!((*m).symh_mask, 31);
            assert_eq!((*m).guest_size, 0xa000);
            assert_eq!((*m).fini, 0x640);
            assert_eq!((*m).init_array, 0x8f00);
            assert_eq!((*m).init_arraysz, (seed % 7) * 8);
            let slot = (*m).base.add(DATA).cast::<usize>();
            let expected = [
                (*m).base.addr(),
                module_sym(m, c"shared".as_ptr()).addr(),
                shared.addr(),
                target as *const () as usize,
                shared.addr(),
                0,
                0x20000000,
                0x10000000,
                module_sym(m, c"private".as_ptr()).addr(),
            ];
            for (i, value) in expected.into_iter().enumerate() {
                assert_eq!(*slot.add(i), plus(value))
            }
            assert_eq!(*slot.add(13), 0x10000000);
            verify_relr(m, seed);
        }
        let manual = (*(*main).base.add(DATA + 0x100).cast::<*mut usize>()).cast::<usize>();
        assert!(!manual.is_null());
        assert_eq!(
            manual,
            *(*other).base.add(DATA + 0x100).cast::<*mut usize>()
        );
        assert_eq!(*manual, 0);
        *manual = 1;
        run_module_inits();
        let slot = (*main).base.add(DATA).cast::<usize>();
        let reader = (failure == 0).then(|| {
            READER_STARTED.store(false, SeqCst);
            READER_STOP.store(false, SeqCst);
            let reader = thread::spawn(watch_modules);
            while !READER_STARTED.load(SeqCst) {
                thread::yield_now()
            }
            reader
        });
        nro_load(a);
        assert!((*a).loaded.load(SeqCst) != 0 && !(*a).pristine.is_null() && (*a).alone == 0);
        if failure == 4 {
            nro_load(a)
        }
        if failure == 6 {
            nro_unload_alone(a)
        }
        let late_a = module_sym(a, c"late".as_ptr());
        let late_b = module_sym(b, c"late".as_ptr());
        assert_eq!(*slot.add(7), plus(late_a.addr()));
        assert_eq!(*slot.add(13), late_a.addr());
        assert_eq!(guest_module_sym((*a).base.addr(), c"late".as_ptr()), late_a);
        assert_eq!(guest_next_sym((*other).base, c"late".as_ptr()), late_a);
        verify_relr(a, seed);
        *(*a).base.add(DATA + 0x800) = 19;
        *(*a).base.add(DATA + 0x2000) = 22;
        nro_load(b);
        assert_eq!(guest_next_sym((*a).base, c"late".as_ptr()), late_b);
        assert_eq!(*slot.add(13), late_a.addr());
        nro_unload(a);
        assert_eq!(*slot.add(7), plus(late_b.addr()));
        assert_eq!(*slot.add(13), late_b.addr());
        nro_load(a);
        assert_eq!(*(*a).base.add(DATA + 0x800), 0);
        assert_eq!(*(*a).base.add(DATA + 0x2000), 0);
        assert_eq!((*a).loads, 2);
        verify_relr(a, seed);
        assert_eq!(guest_next_sym((*b).base, c"late".as_ptr()), late_a);
        assert_eq!(guest_sym(c"late".as_ptr()), late_b);
        nro_unload(b);
        assert_eq!(*slot.add(13), late_a.addr());
        nro_unload(a);
        assert_eq!(*slot.add(13), 0x10000000);
        assert!(guest_sym(c"late".as_ptr()).is_null());
        nro_load_alone(a);
        assert!((*a).loaded.load(SeqCst) != 0 && (*a).alone != 0);
        assert!(guest_sym(c"late".as_ptr()).is_null());
        assert_eq!(*slot.add(13), 0x10000000);
        let own = (*a).base.add(DATA).cast::<usize>();
        assert_eq!(
            *own.add(2),
            plus((*a).base.addr() + (*(*a).symtab.add(2)).value)
        );
        assert_eq!(*own.add(3), plus(module_sym(a, c"forced".as_ptr()).addr()));
        assert_eq!(*own.add(6), add);
        verify_relr(a, seed);
        nro_unload_alone(a);
        assert!((*a).loaded.load(SeqCst) == 0 && (*a).alone == 0);
        if let Some(reader) = reader {
            READER_STOP.store(true, SeqCst);
            reader.join().unwrap();
        }
        let (forced, aliased, resolved, deactivated) = (FORCED, ALIASED, RESOLVED, DEACTIVATED);
        println!(
            "activation {seed} forced={forced} alias={aliased} resolved={resolved} deactivated={deactivated}"
        );
        dm_modules_teardown();
        assert!(g_mod.is_null() && g_nmod == 0 && guest_sym(c"shared".as_ptr()).is_null());
    }
}

fn main() {
    let failure = std::env::args()
        .nth(1)
        .map(|arg| arg.parse().unwrap())
        .unwrap_or(0usize);
    unsafe {
        FAILURE = failure;
        assert_eq!(dm_check_tables(), 0)
    }
    if failure >= 10 {
        loader_layout::malformed(failure - 9)
    }
    if failure == 0 {
        loader_arm32::trials();
        loader_layout::trials();
    }
    fs::create_dir_all("mods").unwrap();
    for seed in 0..if failure == 0 { 256 } else { 1 } {
        activation(seed, failure)
    }
    assert_eq!(failure, 0);
    println!("complete");
}
