//! Synthetic ELF32 relocation tables with inert translation data.
use super::*;

const START: u32 = 0x00400000;
unsafe extern "C" {
    fn arm32_thumb_target(d: *const Descriptor, pc: u32) -> *mut u8;
}

fn symbol(seed: u32, module: u32) -> u32 {
    0x800 + 4 * ((seed * 7 + module * 97) % 256)
}
fn addend(seed: u32, i: u32) -> u32 {
    seed.wrapping_mul(0x9e3779b9) ^ i.wrapping_mul(0xa0300ff1)
}

fn generate(name: &str, seed: u32, module: u32) {
    let mut image = [0u8; 4096];
    let variant = seed + module;
    let text = 4 * (8 + variant % 16);
    let init = 0x300 + variant % 24 * 4;
    word(&mut image, 4, 0x40);
    put(&mut image, 0x40, *b"MOD0");
    word(&mut image, 0x44, 0x40);
    word(&mut image, 0x4c, 0x1800 + seed - 0x40);
    word(&mut image, 0x184, 8);
    let names = [
        "", "shared", "foreign", "private", "weak32", "forced", "host", "strong32",
    ];
    let mut pos = 0x280;
    for (slot, name) in names.iter().enumerate() {
        let i = slot as u32;
        let bind = if (i == 1 && seed % 3 == 1) || i == 3 {
            0
        } else if matches!(i, 4 | 6) {
            2
        } else {
            1
        };
        let s = 0x200 + 16 * slot;
        word(&mut image, s, (pos - 0x280) as u32);
        image[s + 12] = bind << 4;
        image[s + 13] = if i == 1 && seed % 3 == 2 { 2 } else { 0 };
        if matches!(i, 1 | 3 | 5) || (i == 2 && module == 0) {
            image[s + 14] = 1;
            word(&mut image, s + 4, symbol(seed, module) + i * 4);
        }
        image[pos..pos + name.len()].copy_from_slice(name.as_bytes());
        pos += name.len() + 1;
        let kind = if i == 0 {
            23
        } else if !(i + seed).is_multiple_of(2) {
            21
        } else {
            2
        };
        word(&mut image, 0x400 + 8 * slot, 0x600 + 4 * i);
        word(&mut image, 0x404 + 8 * slot, (i << 8) | kind);
        word(&mut image, 0x600 + 4 * slot, addend(seed, i));
    }
    word(&mut image, 0x500, 0x620);
    word(&mut image, 0x504, ((seed % 7 + 1) << 8) | 22);
    let rows = [
        (5, 0x280),
        (6, 0x200),
        (17, 0x400),
        (18, 64),
        (23, 0x500),
        (2, 8),
        (12, init),
        (13, init + 4),
        (25, 0x700),
        (27, seed % 8 * 4),
        (4, if variant & 1 != 0 { 0x180 } else { 0 }),
        (0, 0),
    ];
    for (j, (tag, value)) in rows.into_iter().enumerate() {
        word(&mut image, 0x80 + 8 * j, tag);
        word(&mut image, 0x84 + 8 * j, value);
    }
    fs::write(format!("{name}.bin"), image).unwrap();
    let arch = if variant & 1 != 0 { 0x32 } else { 0x20 };
    let size = 0x4000 + variant % 3 * 0x10000;
    let header = format!(
        "# ARCH {arch:x}\n# TEXT_END {text:x}\n# IMAGE_SIZE {size:x}\n# FILE_IMAGE_LEN {:x}\n# TR_CODE_SIZE 80\n",
        image.len()
    );
    assert!(!header.is_empty() && header.len() < 256);
    fs::write(format!("{name}.fixups.tsv"), header).unwrap();
    fs::write(format!("{name}.tr.bin"), [(variant + 1) as u8; 128]).unwrap();
    let mut index = vec![0x32335241u32, 1, text, 128];
    index.extend((0..text).step_by(4));
    for i in 0..variant % 9 {
        index.extend([2 * i + 1, 4 * (i + 3)])
    }
    fs::write(
        format!("{name}.tr.idx"),
        index
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
}

pub(super) fn trials() {
    let names = ["arm_a", "arm_b"];
    for seed in 0..224u32 {
        for (j, name) in names.iter().enumerate() {
            generate(name, seed, j as u32)
        }
        load(&names, 2);
        // SAFETY: the loader publishes two records backed by the test
        // guest window. Only read symbol and mapping data before teardown.
        unsafe {
            assert!(g_nmod == 2 && g_is_arm32 != 0 && DESC == &raw mut (*g_mod.add(1)).arm32_desc);
            let mut guest = START;
            for j in 0..2u32 {
                let m = g_mod.add(j as usize);
                let base = (*m).base;
                let size = (*m).size;
                let variant = seed + j;
                let init = 0x300 + variant as usize % 24 * 4;
                assert_ne!((*m).is_arm32, 0);
                assert_eq!((*m).guest_base32, guest);
                assert_eq!(base, g_guest32_base.add(guest as usize));
                assert_eq!(size, (1 + variant as usize % 3) * 0x10000);
                assert_eq!((*m).guest_size, 0x2000);
                assert_eq!((*m).nsym, 8);
                assert_eq!((*m).init, init);
                assert_eq!((*m).fini, init + 4);
                assert_eq!((*m).init_array, 0x700);
                assert_eq!((*m).init_arraysz, (seed % 8 * 4) as usize);
                assert_eq!(
                    module_sym(m, c"private".as_ptr()),
                    base.add(symbol(seed, j) as usize + 12)
                );
                for name in [c"weak32", c"absent"] {
                    assert!(module_sym(m, name.as_ptr()).is_null())
                }
                let desc = &(*m).arm32_desc;
                assert_eq!(desc.thumb_count, variant % 9);
                assert_eq!(desc.guest, guest);
                assert_eq!(desc.text_size as usize, (*m).text_end);
                assert_eq!(*desc.tr_base as u32, variant + 1);
                assert_eq!(*(*m).tr_map.cast::<u32>(), guest);
                assert_eq!((*m).tr_map_size, 0x8000);
                for i in 0..variant % 9 {
                    assert_eq!(
                        arm32_thumb_target(desc, guest + 2 * i + 1),
                        desc.tr_base.add(4 * (i as usize + 3))
                    );
                }
                assert!(arm32_thumb_target(desc, guest + 31).is_null());
                let local = guest + symbol(seed, j);
                let first = START + symbol(seed, 0);
                let values = [
                    guest,
                    if seed % 3 != 0 { local + 4 } else { first + 4 },
                    first + 8,
                    local + 12,
                    0,
                    HOST_ENTRY,
                    HOST_ENTRY,
                    HOST_ENTRY,
                ];
                let slots = base.add(0x600).cast::<[u32; 9]>().read();
                for (index, value) in values.into_iter().enumerate() {
                    let i = index as u32;
                    let add = if i == 0 || (i + seed).is_multiple_of(2) {
                        addend(seed, i)
                    } else {
                        0
                    };
                    assert_eq!(slots[index], value.wrapping_add(add));
                }
                assert_eq!(slots[8], values[seed as usize % 7 + 1]);
                let mut line = format!("arm{seed}.{j} {guest:x} {size:x}");
                for slot in slots {
                    write!(line, " {slot:x}").unwrap()
                }
                println!("{line}");
                guest += size as u32;
            }
            run_module_inits();
            assert!(INIT_ADDR == START + (*g_mod).init as u32);
            dm_modules_teardown();
            assert!(g_mod.is_null() && g_nmod == 0 && g_is_arm32 == 0 && g_guest32_base.is_null());
        }
    }
}
