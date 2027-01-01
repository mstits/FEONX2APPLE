// SPDX-License-Identifier: MIT
// Synthetic level layout and movie-output callbacks. No GPU or decoder needed.
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
#[path = "../nvn_movie.rs"]
mod nvn_movie;

use core::{cell::RefCell, ffi::c_void, ptr};
use layout::{TexDesc, TexLayout};

type Arg = *const c_void;
type Write = unsafe extern "C" fn(Arg, Arg, i32, i32, usize, *mut i32, *mut i32) -> i32;
type Range = unsafe extern "C" fn(Arg, u32, u32, *mut u64, *mut u64) -> i32;
type Signal = unsafe extern "C" fn(*mut c_void) -> i32;

unsafe extern "C" {
    fn ref_nvn_tex_layout(desc: *const TexDesc, out: *mut TexLayout);
    fn ref_nvn_tex_level_range(t: Arg, level: u32, layer: u32, lo: *mut u64, hi: *mut u64) -> i32;
    fn nvn_tex_level_range(t: Arg, level: u32, layer: u32, lo: *mut u64, hi: *mut u64) -> i32;
    fn ref_nvn_host_write_texture(
        t: Arg,
        src: Arg,
        w: i32,
        h: i32,
        row: usize,
        tw: *mut i32,
        th: *mut i32,
    ) -> i32;
    fn nvn_host_write_texture(
        t: Arg,
        src: Arg,
        w: i32,
        h: i32,
        row: usize,
        tw: *mut i32,
        th: *mut i32,
    ) -> i32;
    fn ref_nvn_host_signal_sync(sync: *mut c_void) -> i32;
    fn nvn_host_signal_sync(sync: *mut c_void) -> i32;
}

#[repr(C)]
struct Texture {
    magic: u32,
    desc: TexDesc,
    mode: u32,
    storage: TexLayout,
    tail: [u64; 5],
}

#[derive(Debug, PartialEq)]
enum Event {
    Stage(usize, usize, i32, i32, usize),
    Fallback(usize, usize, [i32; 6], usize, usize, usize),
}
thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

#[unsafe(no_mangle)]
extern "C" fn mtl_tex_movie_write(t: Arg, src: Arg, w: i32, h: i32, row: usize) -> i32 {
    EVENTS.with_borrow_mut(|e| e.push(Event::Stage(t.addr(), src.addr(), w, h, row)));
    (row % 3) as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_write_texels(
    t: Arg,
    view: Arg,
    region: *const [i32; 6],
    src: *const u8,
    row: usize,
    image: usize,
) {
    let r = unsafe { region.read_unaligned() };
    EVENTS.with_borrow_mut(|e| {
        e.push(Event::Fallback(
            t.addr(),
            view.addr(),
            r,
            src.addr(),
            row,
            image,
        ))
    });
}

fn bounds(t: &Texture, seed: u32) {
    let arg = ptr::from_ref(t).cast();
    for level in [0, seed % t.desc.levels, t.desc.levels - 1, t.desc.levels] {
        for layer in [0, seed % 5, t.storage.layers, u32::MAX] {
            let run = |f: Range| {
                let mut lo = 0x1234_5678;
                let mut hi = 0x9876_abcd;
                let result = unsafe { f(arg, level, layer, &mut lo, &mut hi) };
                (result, lo, hi)
            };
            assert_eq!(
                run(ref_nvn_tex_level_range),
                run(nvn_tex_level_range),
                "seed {seed}, level {level}, layer {layer}"
            );
        }
    }
}

fn output(t: &Texture, seed: u32) {
    let source = [seed; 16];
    let valid = ptr::from_ref(t).cast::<c_void>();
    for case in 0..10 {
        let tex = match case {
            0 => ptr::null(),
            1 => valid.wrapping_byte_add(1),
            2 => ptr::without_provenance(8),
            _ => valid,
        };
        let src = if matches!(case, 3 | 9) {
            ptr::null()
        } else {
            source.as_ptr().cast()
        };
        let w = seed as i32 * 3 - 11;
        let h = seed as i32 * 7 - 5;
        let row = (seed as usize * 256) + case;
        let run = |f: Write| {
            let mut dims = [i32::MIN, i32::MAX];
            let tw = if matches!(case, 4 | 8 | 9) {
                ptr::null_mut()
            } else {
                &raw mut dims[0]
            };
            let th = match case {
                5 | 8 | 9 => ptr::null_mut(),
                6 => tw,
                _ => &raw mut dims[1],
            };
            let format = unsafe { f(tex, src, w, h, row, tw, th) };
            let events = EVENTS.with_borrow_mut(core::mem::take);
            (format, dims, events)
        };
        assert_eq!(
            run(ref_nvn_host_write_texture),
            run(nvn_host_write_texture),
            "seed {seed}, case {case}"
        );
    }
}

fn signal(seed: u32) {
    for case in 0..3 {
        let run = |f: Signal| {
            let mut words = [
                u64::MAX,
                (u64::from(seed) << 32) | 0x434e5953,
                u64::MAX - u64::from(seed),
                0x5a5a,
            ];
            let sync = match case {
                0 => ptr::null_mut(),
                1 => words.as_mut_ptr().cast(),
                _ => (&raw mut words[1]).cast(),
            };
            let result = unsafe { f(sync) };
            (result, words)
        };
        assert_eq!(
            run(ref_nvn_host_signal_sync),
            run(nvn_host_signal_sync),
            "seed {seed}, case {case}"
        );
    }
}

#[unsafe(no_mangle)]
extern "C" fn verify_movie() {
    assert_eq!(size_of::<Texture>(), 128);
    for seed in 0..512u32 {
        let desc = TexDesc {
            target: [1, 2, 3, 6, 7, 10][seed as usize % 6],
            format: [1, 0x25, 0x41, 0x4b, 0x79, 0x80, 0x91, 0x9a][seed as usize % 8],
            width: 1 + seed * 3,
            height: 1 + seed * 19 % 1080,
            depth: 1 + seed % 8,
            levels: 1 + seed % 10,
            flags: if seed.is_multiple_of(11) { 0x10 } else { 0 },
            ..TexDesc::default()
        };
        let mut storage = TexLayout::default();
        unsafe { ref_nvn_tex_layout(&desc, &mut storage) };
        match seed % 9 {
            0 => storage.size = storage.size.saturating_sub(1),
            1 => storage.layer_size = 1,
            2 => storage.layer_size = u64::MAX - u64::from(seed),
            3 => storage.size = 0,
            _ => (),
        }
        let mut t = Texture {
            magic: u32::from_le_bytes(*b"TEX\0"),
            desc,
            mode: seed,
            storage,
            tail: [0; 5],
        };
        bounds(&t, seed);
        output(&t, seed);
        t.magic ^= 1;
        output(&t, seed);
        signal(seed);
    }
    println!("NVN movie texture writes, level bounds and CPU sync matched 512 synthetic rounds");
}
