//! Exercise SDK ordering and metadata parsing using inert, aligned images.
//! Never dispatch any instructions stored in the fixtures.
#![cfg_attr(loader_asan, feature(sanitize))]
include!("loader_records.rs");
use std::fmt::Write as _;

const LIST: &CStr = c"_ZN2nn8settings25GetAvailableLanguageCodesEPNS0_12LanguageCodeEi";
const COUNT: &CStr = c"_ZN2nn8settings29GetAvailableLanguageCodeCountEv";
const SET16: &CStr = c"_ZN2nn5swkbd14SetInitialTextEPNS0_15ShowKeyboardArgEPKDs";
const SET8: &CStr = c"_ZN2nn5swkbd18SetInitialTextUtf8EPNS0_15ShowKeyboardArgEPKc";

extern "C" fn language_list() {}
extern "C" fn language_count() {}
fn reset_gates() {}
#[unsafe(no_mangle)]
extern "C" fn arm32_teardown() {}

// An alias to another active replacement fails dm_check_tables. Both
// language overrides must be disabled by the SDK for this table to pass.
// As in registration.h, the loader walks the whole section as entries.
// Keep ASan redzones out of the table while instrumenting all callbacks.
#[used]
#[cfg_attr(loader_asan, sanitize(address = "off"))]
#[unsafe(link_section = "__DATA,swforce")]
static ENTRIES: [Entry; 4] = [
    Entry::direct(LIST, language_list, c"fixture"),
    Entry::direct(COUNT, language_count, c"fixture"),
    Entry::alias(c"list_alias", LIST, c"fixture"),
    Entry::alias(c"count_alias", COUNT, c"fixture"),
];
unsafe extern "C" {
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn dm_sdk_modules(out: *mut *mut Module, limit: i32) -> i32;
    fn dm_sdk_major() -> i32;
    fn dm_sdk_ounce() -> i32;
    fn dm_sdk_nvn1_minor() -> i32;
    fn dm_sdk_nvn2_item(item: u32, out: *mut i32) -> i32;
    fn dm_sdk_swkbd_workbuf_offset() -> usize;
}

const RO: usize = 0x2000;
const DATA: usize = 0x3000;
const LIMIT: usize = 0x3800;
const SIZE: usize = 0x4000;
#[repr(align(4096))]
struct Image([u8; SIZE]);
impl Image {
    fn string(&mut self, off: usize, value: &str) {
        self.0[off..off + value.len()].copy_from_slice(value.as_bytes());
        self.0[off + value.len()] = 0;
    }
    fn words(&mut self, off: usize, words: &[u32]) {
        for (slot, w) in self.0[off..]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .take(words.len())
            .zip(words)
        {
            slot.copy_from_slice(&w.to_le_bytes());
        }
    }
}

fn label(s: &str) -> [c_char; 16] {
    let mut bytes = [0; 16];
    for (dst, src) in bytes[..15].iter_mut().zip(s.bytes()) {
        *dst = src as c_char
    }
    bytes
}
fn order(i: usize, line: &mut String) {
    const NAMES: [&str; 25] = [
        "main",
        "subsdk17",
        "subsdk9",
        "sdk",
        "subsdk0",
        "subsdk0b",
        "subsdk01",
        "subsdk",
        "subsdk000",
        "sdk",
        "subsdk1",
        "SUBSDK1",
        "subsdk123456789",
        "subsdk-8",
        "subsdk4",
        "subsdk15",
        "subsdk2",
        "subsdk10",
        "subsdk77",
        "subsdk8",
        "subsdk00",
        "subsdk023",
        "subsdk90",
        "subsdk35",
        "subsdk+1",
    ];
    const N: usize = NAMES.len();
    // SAFETY: ownership of this zeroed array passes to dm_modules_teardown.
    unsafe {
        g_mod = calloc(N, size_of::<Module>()).cast();
        assert!(!g_mod.is_null());
        g_nmod = if !i.is_multiple_of(11) { N } else { i % N } as i32;
        for j in 0..N {
            (*g_mod.add(j)).name = label(NAMES[(i + 7 * j) % N]);
        }
        for cap in [-1, 0, 1, 16, (i % (N + 1)) as i32, N as i32] {
            let mut list = [ptr::null_mut(); N + 1];
            let n = dm_sdk_modules(list.as_mut_ptr(), cap);
            assert!((0..=N as i32).contains(&n) && n <= cap.max(0));
            assert!(list[n as usize].is_null());
            write!(line, " {n}[").unwrap();
            for &m in &list[..n as usize] {
                assert!(m >= g_mod && m < g_mod.add(g_nmod as usize));
                write!(line, "{},", m.offset_from(g_mod)).unwrap();
            }
            line.push(']');
        }
    }
}

fn version(img: &mut Image, i: usize) {
    img.string(RO, "_nnSdk-88 NintendoSDK_nnSdk-Bad__2");
    let tags = [
        "NintendoSDK_nnSdk-",
        "NintendoSdk_nnSdk-Generic_",
        "nINTENdoSDk_nnSdk-A",
        "NintendoSDK_nnSdk-_",
        "NintendoSDK_nnSdk-Var__",
        "XintendoSDK_nnSdk-",
        "NintendoSDK_nnSdk-a_",
        "NintendoSDK_nnSdk-",
        "NintendoSDK_nnSdk-Generic_",
    ];
    let pos = match i % 9 {
        8 => LIMIT + 40,
        7 => DATA + 128,
        _ => RO + 96,
    };
    img.string(pos, &format!("{}{}_12_17", tags[i % 9], i % 43));
    if i.is_multiple_of(19) {
        img.string(RO + 48, "NintendoSDK_nnSdk-0_12")
    }
    if i.is_multiple_of(29) {
        img.string(LIMIT + 96, "spec: Ounce")
    }
    if i.is_multiple_of(31) {
        img.string(RO + 48, "NintendoSDK_nnSdk-4294967295")
    }
}
fn language(img: &mut Image, i: usize) {
    let versions = [
        "20.5.19", "20.5.25", "21.4.0", "21.4.1", "22.2.8", "22.2.10", "21.4.4", "21.4.01",
    ];
    let spec = if !i.is_multiple_of(11) { "Ounce" } else { "NX" };
    let tag = format!(
        "FS_ACCESS: {{ sdk_version: {}, spec: {spec} }}",
        versions[i % 8]
    );
    img.string(RO + 240, "FS_ACCESS: { sdk_version: ? }");
    let p = match i % 7 {
        0 => DATA + 16,
        1 => DATA - tag.len() + 1,
        2 => DATA - tag.len(),
        _ => RO + 360,
    };
    img.string(p, &tag);
}
fn adr(off: usize) -> u32 {
    let imm = off as u32;
    ((imm & 3) << 29) | (((imm >> 2) & 0x7ffff) << 5)
}

fn nvn1(img: &mut Image, i: usize, pc: usize, table: usize) {
    let (a, b): (usize, usize) = if i & 1 == 1 {
        (0x600, 0x640)
    } else {
        (0x640, 0x600)
    };
    let variant = i % 19;
    let table = match variant {
        1 => DATA - 4,
        2 => table + 1,
        _ => table,
    };
    img.words(
        pc,
        &[
            0x90000009 | adr(table / 4096 - pc / 4096),
            0x91000129 | (((table & 4095) as u32) << 10),
            0xb8a87928 ^ u32::from(variant == 3),
            0x8b090108,
            0x528006a0,
            0xd61f0100,
        ],
    );
    img.words(
        table,
        &[
            (a.wrapping_sub(table) as u32).wrapping_add(u32::from(variant == 4)),
            if variant == 5 {
                0
            } else {
                b.wrapping_sub(table) as u32
            },
        ],
    );
    img.words(
        a,
        &[
            0xa9427bfd,
            0xa9414ff4,
            0x9100c3ff,
            if variant == 6 { 0 } else { 0xd65f03c0 },
        ],
    );
    let branch = 0x14000000 | ((a.wrapping_sub(b + 4) as u32 / 4) & 0x03ffffff);
    img.words(
        b,
        &[
            0x52800000 | (((i as u32 * 157) & 0xffff) << 5),
            branch + u32::from(variant == 7),
        ],
    );
}
fn nvn2(img: &mut Image, i: usize) -> u32 {
    let variant = i % 23;
    let last = 2 + i % 24;
    let pc = 0x1000 + (i % 79) * 4;
    let table = match variant {
        1 => LIMIT - last,
        2 => LIMIT - last - 1,
        3 => RO - 128,
        _ => RO + 0xb00,
    };
    let cases: usize = if i & 1 == 1 { 0x800 } else { 0x1500 };
    img.words(
        pc - 32,
        &[if variant == 6 {
            0x7100041f
        } else {
            0x7100001f | ((last as u32) << 10)
        }],
    );
    img.words(
        pc,
        &[
            0x52801ce0,
            if variant == 7 {
                0
            } else {
                0x10000001 | adr(cases.wrapping_sub(pc + 4))
            },
            0x90000002 | adr(table / 4096 - (pc + 8) / 4096),
            if variant == 8 {
                0
            } else {
                0x91000042 | (((table & 4095) as u32) << 10)
            },
            if variant == 4 { 0 } else { 0x38606800 },
        ],
    );
    img.words(pc + 32, &[if variant == 5 { 0 } else { 0xd61f0020 }]);
    for j in 0..=last {
        img.0[table + j] = (j * 2) as u8;
        let entry = 0x52800000 | ((((i * 257 + j) & 0xffff) as u32) << 5) | u32::from(j % 7 == 3);
        img.words(
            cases + j * 8,
            &[entry, if j % 7 == 2 { 0 } else { 0x14000000 }],
        );
    }
    last as u32
}

fn keyboard(img: &mut Image, i: usize, names: [u32; 4]) -> [Symbol; 6] {
    let [list, count, u16_name, u8_name] = names;
    let symbol = |name, info, section: bool, value, size| Symbol {
        name,
        info,
        other: 0,
        section: u16::from(section),
        value,
        size,
    };
    let mut entries = [
        Symbol::default(),
        symbol(list, 16, i % 13 != 2, 0x10, 8),
        symbol(count, 16, i % 13 != 3, 0x20, 8),
        symbol(u16_name, 0, true, 0x30, 8), // earlier local definition
        symbol(u16_name, 16, !i.is_multiple_of(5), 0x1900, 24),
        symbol(u8_name, 16, i % 5 != 1, 0x1a00, 24),
    ];
    for (j, s) in entries.iter_mut().enumerate().skip(4) {
        let rn = ((i % 31) as u32) << 5;
        let off = 0x3c8 + (i % 392) as u32 * 8;
        let a = 0xb9000001 | rn | (0xf0 << 10);
        let c = 0xf9400003 | rn | ((off / 8) << 10);
        let mut words = [a, 0xb9000002 | rn | (0xf1 << 10), c, a, c];
        let location = s.value;
        match i % 21 {
            0 => words[1] ^= 32,
            1 => words[3] ^= 64,
            2 => words[4] ^= 1024,
            3 if j == 5 => {
                words[2] = 0xf9400003 | rn | (0x80 << 10);
                words[4] = words[2];
            }
            4 => s.size = 12,
            5 => s.size = 0x1001,
            6 => s.value += 1,
            7 => s.value = RO - 8,
            8 => {
                words[2] = 0xf9400003 | rn | (0x78 << 10);
                words[4] = words[2];
            }
            _ => (),
        }
        img.words(location, &words);
    }
    entries
}

fn main() {
    let mut hits = [0u32; 5];
    let mut strings = vec![0u8];
    let names = [LIST, COUNT, SET16, SET8].map(|name| {
        let offset = strings.len() as u32;
        strings.extend(name.to_bytes_with_nul());
        offset
    });
    for i in 0..768 {
        let mut line = i.to_string();
        order(i, &mut line);
        let mut images: [Image; 4] = std::array::from_fn(|_| Image([0; SIZE]));
        version(&mut images[0], 42);
        let index = 1 + i % 3;
        version(&mut images[index], i);
        if i % 10 == 0 && index != 3 {
            version(&mut images[3], 7)
        }
        let img = &mut images[index];
        language(img, i);
        nvn1(img, i, 0x100 + (i % 97) * 4, RO + 0x800);
        if i % 19 == 8 {
            nvn1(img, i, 0x400, RO + 0x820)
        }
        let last = nvn2(img, i);
        let symbols = keyboard(img, i, names);
        // SAFETY: order allocated at least four records. Images, symbols and
        // strings outlive all probes. Detach borrowed images before teardown.
        unsafe {
            g_nmod = 4;
            for (k, name) in ["main", "subsdk11", "subsdk2", "sdk"]
                .into_iter()
                .enumerate()
            {
                let m = g_mod.add(k);
                (*m).name = label(name);
                (*m).base = images[k].0.as_mut_ptr();
                (*m).size = SIZE;
                (*m).text_end = RO;
                (*m).ro_off = RO;
                (*m).data_off = DATA;
                (*m).key_page_off = LIMIT;
            }
            let m = g_mod.add(index);
            if i % 37 == 0 {
                (*g_mod.add(3)).name = label("plugin")
            }
            if i % 17 == 0 {
                (*m).is_arm32 = 1
            } else {
                (*m).symtab = symbols.as_ptr();
                (*m).strtab = strings.as_ptr().cast();
                (*m).nsym = 6;
            }
            let major = dm_sdk_major();
            let ounce = dm_sdk_ounce();
            let local = i32::from(dm_check_tables() == 0);
            let minor = dm_sdk_nvn1_minor();
            let offset = dm_sdk_swkbd_workbuf_offset();
            write!(line, " {major} {ounce} {local} {minor} {offset}").unwrap();
            hits[0] += u32::from(major >= 0);
            hits[1] += local as u32;
            hits[2] += u32::from(minor >= 0);
            hits[4] += u32::from(offset != 0);
            for j in 0..=last + 1 {
                let mut value = -2;
                let ok = dm_sdk_nvn2_item(j, &mut value);
                write!(line, " {ok}/{value}").unwrap();
                if j == 0 {
                    hits[3] += ok as u32
                }
                if ok == 0 {
                    assert_eq!(value, -2)
                }
            }
            let mut ignored = -2;
            assert_eq!(dm_sdk_nvn2_item(u32::MAX, &mut ignored), 0);
            assert_eq!(ignored, -2);
            // Cached probes must survive changes to strings and dispatch.
            ptr::write_bytes((*m).base.add(RO), 0, 512);
            ptr::write_bytes((*m).base.add(0x1000), 0, 512);
            assert_eq!(dm_sdk_major(), major);
            assert_eq!(dm_sdk_ounce(), ounce);
            let mut value = -2;
            let ok = dm_sdk_nvn2_item(1, &mut value);
            println!("{line} {ok}/{value}");
            for k in 0..4 {
                (*g_mod.add(k)).base = ptr::null_mut()
            }
            dm_modules_teardown();
            assert!(g_mod.is_null() && g_nmod == 0);
        }
    }
    let [versions, lang, v1, v2, work] = hits;
    println!("hits {versions} {lang} {v1} {v2} {work}");
    assert!(hits.into_iter().all(|count| count >= 200));
}
