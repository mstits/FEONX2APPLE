// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Texture level bounds and native movie decoder output. Object prefixes
// follow nvn_obj.h. Guest buffers are never borrowed across replay calls.
use crate::layout::{TexDesc, nvn_tex_level_offset};
use core::{ffi::c_void, mem::offset_of, ptr};

type Arg = *const c_void;

#[repr(C)]
struct TexturePrefix {
    magic: u32,
    desc: TexDesc,
    mode: u32,
    size: u64,
    layer_size: u64,
}

#[repr(C)]
struct Sync {
    magic: u32,
    fenced: u32,
    fence: u64,
}

const _: () = {
    assert!(offset_of!(TexturePrefix, desc) == 4);
    assert!(offset_of!(TexturePrefix, size) == 48 && offset_of!(TexturePrefix, layer_size) == 56);
    assert!(size_of::<Sync>() == 16 && offset_of!(Sync, fence) == 8);
};

unsafe extern "C" {
    static mach_task_self_: u32;
    fn vm_read_overwrite(task: u32, address: usize, len: usize, out: usize, got: *mut usize)
    -> i32;
    fn mtl_tex_movie_write(t: Arg, src: Arg, width: i32, height: i32, row: usize) -> i32;
    fn feo_nvn_write_texels(
        t: Arg,
        view: Arg,
        region: *const [i32; 6],
        src: *const u8,
        row: usize,
        image: usize,
    );
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_tex_level_range(
    t: Arg,
    level: u32,
    layer: u32,
    lo: *mut u64,
    hi: *mut u64,
) -> i32 {
    let t = t.cast::<TexturePrefix>();
    let desc = unsafe { (&raw const (*t).desc).read_unaligned() };
    let stride = unsafe { (&raw const (*t).layer_size).read_unaligned() };
    let size = unsafe { (&raw const (*t).size).read_unaligned() };
    let start = unsafe { nvn_tex_level_offset(&desc, level) };
    let next = level.wrapping_add(1);
    let end = if next < desc.levels {
        unsafe { nvn_tex_level_offset(&desc, next) }
    } else {
        stride
    };
    let base = u64::from(layer).wrapping_mul(stride);
    let bound = base.wrapping_add(end);
    if end <= start || end > stride || bound > size {
        return -1;
    }
    unsafe {
        lo.write_unaligned(base.wrapping_add(start));
        hi.write_unaligned(bound);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_host_write_texture(
    tex: Arg,
    src: Arg,
    w: i32,
    h: i32,
    row: usize,
    tw: *mut i32,
    th: *mut i32,
) -> i32 {
    // The decoder may pass a non-pointer token. Probe the magic word before
    // reading any fields or writing optional dimension outputs.
    let mut magic = 0u32;
    let mut got = 0;
    if tex.is_null()
        || tex.addr() & 7 != 0
        || unsafe {
            vm_read_overwrite(
                mach_task_self_,
                tex.addr(),
                4,
                (&raw mut magic).addr(),
                &mut got,
            )
        } != 0
        || got != 4
        || magic != u32::from_le_bytes(*b"TEX\0")
    {
        return -1;
    }
    let t = tex.cast::<TexturePrefix>();
    unsafe {
        if !tw.is_null() {
            tw.write_unaligned((*t).desc.width as i32);
        }
        if !th.is_null() {
            th.write_unaligned((*t).desc.height as i32);
        }
        // A null source only queries the format and dimensions. Otherwise
        // prefer direct staging and fall back to a level-zero region write.
        if !src.is_null() && mtl_tex_movie_write(tex, src, w, h, row) == 0 {
            let region = [0, 0, 0, w, h, 1];
            feo_nvn_write_texels(tex, ptr::null(), &region, src.cast(), row, 0);
        }
        (*t).desc.format
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_host_signal_sync(sync: *mut c_void) -> i32 {
    let sync = sync.cast::<Sync>();
    if sync.is_null()
        || unsafe { (&raw const (*sync).magic).read_unaligned() } != u32::from_le_bytes(*b"SYNC")
    {
        return -1;
    }
    // CPU completion uses the always-complete fence zero.
    unsafe {
        (&raw mut (*sync).fence).write_unaligned(0);
        (&raw mut (*sync).fenced).write_unaligned(1);
    }
    0
}
