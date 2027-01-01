// SPDX-License-Identifier: MIT
//! Real command-buffer readbacks for the Vulkan Metal encoder. The planner,
//! replay frame, command records, and encoder all use the actual host ABI.
// The scratch tree contains only the production modules needed by this check.
include!("modules.rs");

use std::{
    ffi::{CStr, CString, c_char},
    ptr::{from_mut, null_mut},
    sync::OnceLock,
};
use vk_draw::{Buffer, Replay};
use vk_metal::*;

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
    fn free(ptr: Id);
    fn feo_vk_blit_image(state: Id, command: *const Blit);
    fn feo_vk_resolve_image(state: Id, command: *const Resolve);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_log(format: *const c_char) {
    panic!("unexpected encoder diagnostic: {:?}", unsafe {
        CStr::from_ptr(format)
    });
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_record_oom(bytes: usize) -> ! {
    panic!("out of memory allocating {bytes} bytes")
}

#[unsafe(no_mangle)]
unsafe extern "C" fn host_msl_lib(device: Id, _: Id, name: *const c_char, error: *mut Id) -> Id {
    unsafe {
        let source = match CStr::from_ptr(name).to_bytes() {
            b"vk_fan" => include_str!("vk_fan.metal"),
            b"clear" => include_str!("clear.metal"),
            _ => panic!("unexpected shader library"),
        };
        let source = CString::new(source).unwrap();
        let library = msg!(device, "newLibraryWithSource:options:error:" => Id,
                           string(&source) => Id, null_mut() => Id, error => *mut Id);
        assert!(!library.is_null());
        autorelease(library)
    }
}

// Synthetic VkBuffer handles refer directly to their retained Metal allocation.
#[unsafe(no_mangle)]
extern "C" fn feo_vk_mem_buf(buffer: Id) -> Id {
    buffer
}

mod vk_device {
    use super::*;
    pub(crate) fn device() -> Id {
        static DEVICE: OnceLock<usize> = OnceLock::new();
        *DEVICE.get_or_init(|| {
            let d = unsafe { MTLCreateSystemDefaultDevice() };
            assert!(!d.is_null(), "No Metal device");
            d as usize
        }) as Id
    }
}

// Minimal queue for single-threaded submissions. Every encoder callback
// invoked here performs the corresponding operation on a real command buffer.
mod vk_host {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64};
    pub(crate) static N_COPY: AtomicU64 = AtomicU64::new(0);
    pub(crate) static N_DRAW: AtomicU64 = AtomicU64::new(0);
    pub(crate) static DONE: AtomicU64 = AtomicU64::new(0);
    pub(crate) static FAN_PIPES: AtomicU32 = AtomicU32::new(1);
    unsafe extern "C" {
        pub(crate) fn split_submit(state: Id);
        pub(crate) fn wait_done(serial: u64);
    }

    pub(crate) unsafe fn blit(state: Id, _: u32) -> Id {
        unsafe {
            let s = &mut *state.cast::<Replay>();
            assert!(s.re.is_null() && s.ce.is_null());
            if s.be.is_null() {
                s.be = msg!(s.cb, "blitCommandEncoder" => Id);
                assert!(!s.be.is_null());
            }
            s.be
        }
    }

    unsafe fn end(slot: &mut Id) {
        if !slot.is_null() {
            unsafe { msg!(*slot, "endEncoding" => ()) };
            *slot = null_mut();
        }
    }

    pub(crate) unsafe fn end_blit(state: Id) {
        unsafe { end(&mut (*state.cast::<Replay>()).be) }
    }
    pub(crate) unsafe fn end_comp(state: Id) {
        unsafe { end(&mut (*state.cast::<Replay>()).ce) }
    }
    pub(crate) unsafe fn end_rp(state: Id, _: i32) {
        unsafe { end(&mut (*state.cast::<Replay>()).re) }
    }
    pub(crate) unsafe fn load_rp(state: Id) {
        unsafe {
            let s = &*state.cast::<Replay>();
            let at = attachment(s.rpd, s.formats[0].is_null());
            msg!(at, "setLoadAction:" => (), 1 => usize);
            let stencil = msg!(s.rpd, "stencilAttachment" => Id);
            if !msg!(stencil, "texture" => Id).is_null() {
                msg!(stencil, "setLoadAction:" => (), 1 => usize);
            }
        }
    }
    pub(crate) unsafe fn reopen_rp(state: Id) {
        unsafe {
            let s = &mut *state.cast::<Replay>();
            s.re = msg!(s.cb, "renderCommandEncoderWithDescriptor:" => Id, s.rpd => Id);
            assert!(!s.re.is_null());
            s.cut = 0;
        }
    }
}

struct Object(Id);
impl Drop for Object {
    fn drop(&mut self) {
        unsafe { release(self.0) }
    }
}

fn checked(object: Id) -> Object {
    assert!(!object.is_null());
    Object(object)
}

fn shared(bytes: usize) -> Object {
    unsafe {
        checked(
            msg!(vk_device::device(), "newBufferWithLength:options:" => Id, bytes => usize, 0 => usize),
        )
    }
}

fn contents(object: &Object) -> *mut u8 {
    unsafe { msg!(object.0, "contents" => *mut u8) }
}

#[repr(C)]
struct Image {
    texture: Id,
    format: *const vk_format::Format,
    vk: u32,
    kind: u32,
    extent: [u32; 3],
    mips: u32,
    layers: u32,
    samples: u32,
}
impl Drop for Image {
    fn drop(&mut self) {
        unsafe { release(self.texture) }
    }
}

impl Image {
    fn new(vk: u32, w: u32, h: u32, layers: u32, samples: u32) -> Self {
        Self::texture(vk, [w, h, 1], layers, samples)
    }
    fn texture(vk: u32, extent: [u32; 3], layers: u32, samples: u32) -> Self {
        let [w, h, depth] = extent;
        unsafe {
            let format = vk_format::feo_vk_fmt_of(vk);
            assert!(!format.is_null());
            let d = checked(new(c"MTLTextureDescriptor"));
            let kind = if depth > 1 {
                7
            } else if samples > 1 {
                4
            } else if layers > 1 {
                3
            } else {
                2
            };
            msg!(d.0, "setTextureType:" => (), kind => usize);
            msg!(d.0, "setPixelFormat:" => (), (*format).pixel => usize);
            msg!(d.0, "setWidth:" => (), w as usize => usize);
            msg!(d.0, "setHeight:" => (), h as usize => usize);
            msg!(d.0, "setDepth:" => (), depth as usize => usize);
            msg!(d.0, "setArrayLength:" => (), layers as usize => usize);
            msg!(d.0, "setSampleCount:" => (), samples as usize => usize);
            msg!(d.0, "setStorageMode:" => (), 2 => usize);
            msg!(d.0, "setUsage:" => (), 5 => usize);
            let texture = msg!(vk_device::device(), "newTextureWithDescriptor:" => Id, d.0 => Id);
            assert!(
                !texture.is_null(),
                "texture {vk} layers={layers} samples={samples}"
            );
            Self {
                texture,
                format,
                vk,
                kind: if depth > 1 { 2 } else { 1 },
                extent,
                mips: 1,
                layers,
                samples,
            }
        }
    }

    fn aspect(&self) -> u32 {
        if matches!(self.vk, 125 | 126 | 130) {
            2
        } else {
            1
        }
    }

    fn subresource(&self) -> [u32; 4] {
        [self.aspect(), 0, 0, self.layers]
    }

    fn transfer(&mut self, state: Id, storage: &Object, readback: bool, row: u32) {
        self.transfer_aspect(state, storage, readback, row, self.aspect());
    }

    fn transfer_aspect(
        &mut self,
        state: Id,
        storage: &Object,
        readback: bool,
        row: u32,
        aspect: u32,
    ) {
        #[repr(C)]
        struct Copy {
            src: Id,
            dst: Id,
            count: u32,
            offset: u64,
            stride: u32,
            rows: u32,
            layers: [u32; 4],
            origin: [u32; 3],
            extent: [u32; 3],
        }
        unsafe {
            let len = msg!(storage.0, "length" => u64);
            let mut b = Buffer {
                size: len,
                usage: 0,
                memory: storage.0,
                offset: 64,
            };
            let mut x = Copy {
                src: from_mut(&mut b).cast(),
                dst: from_mut(self).cast(),
                count: 1,
                offset: 64,
                stride: row,
                rows: self.extent[1],
                layers: [aspect, 0, 0, self.layers],
                origin: [0; 3],
                extent: self.extent,
            };
            if readback {
                std::mem::swap(&mut x.src, &mut x.dst);
            }
            vk_encode::transfer_buffer(
                state,
                if readback { 16 } else { 12 },
                from_mut(&mut x).cast(),
            );
        }
    }
}

#[repr(C)]
struct Blit {
    src: *const Image,
    dst: *const Image,
    filter: u32,
    count: u32,
    source: [u32; 4],
    a: [[u32; 3]; 2],
    destination: [u32; 4],
    b: [[u32; 3]; 2],
}

#[repr(C)]
struct Resolve {
    src: *const Image,
    dst: *const Image,
    count: u32,
    source: [u32; 4],
    a: [u32; 3],
    destination: [u32; 4],
    b: [u32; 3],
    size: [u32; 3],
}

unsafe fn attachment(pass: Id, depth: bool) -> Id {
    unsafe {
        if depth {
            msg!(pass, "depthAttachment" => Id)
        } else {
            let colors = msg!(pass, "colorAttachments" => Id);
            msg!(colors, "objectAtIndexedSubscript:" => Id, 0 => usize)
        }
    }
}

fn clear(s: &mut Replay, image: &Image, rect: [u32; 6], value: u32) {
    clear_planes(s, image, rect, image.aspect(), [value, 0], false);
}

fn clear_planes(
    s: &mut Replay,
    image: &Image,
    rect: [u32; 6],
    aspect: u32,
    values: [u32; 2],
    initial: bool,
) {
    unsafe {
        vk_host::end_blit(from_mut(s).cast());
        let depth = image.aspect() == 2;
        let pass = msg!(class(c"MTLRenderPassDescriptor"), "renderPassDescriptor" => Id);
        let at = attachment(pass, depth);
        let layers = image.layers.max(image.extent[2]);
        msg!(at, "setTexture:" => (), image.texture => Id);
        msg!(at, "setStoreAction:" => (), 1 => usize);
        if image.vk == 130 {
            let stencil = msg!(pass, "stencilAttachment" => Id);
            msg!(stencil, "setTexture:" => (), image.texture => Id);
            msg!(stencil, "setStoreAction:" => (), 1 => usize);
        }
        msg!(pass, "setRenderTargetArrayLength:" => (), layers as usize => usize);
        s.rpd = pass;
        s.formats[0] = if depth {
            null_mut()
        } else {
            image.format.cast_mut().cast()
        };
        s.layers = layers;
        s.cut = 1;
        let mut cmd = [
            1, 1, aspect, 0, values[0], values[1], 0, 0, rect[0], rect[1], rect[2], rect[3],
            rect[4], rect[5],
        ];
        let state = from_mut(s).cast();
        if initial {
            // begin_pass clears a partial render area before opening the guest encoder.
            let p = cmd.as_mut_ptr();
            vk_encode::clear_attachment_rects(state, p.add(2).cast(), p.add(8).cast(), 1);
        } else {
            vk_encode::clear_attachments(state, cmd.as_mut_ptr().cast());
            vk_host::end_rp(state, 1);
        }
    }
}

fn issue(queue: Id) -> Replay {
    unsafe {
        let cb = msg!(queue, "commandBuffer" => Id);
        assert!(!cb.is_null());
        let mut s: Replay = std::mem::zeroed();
        s.cb = cb;
        s
    }
}

fn complete(s: &mut Replay) {
    unsafe {
        vk_host::end_blit(from_mut(s).cast());
        msg!(s.cb, "commit" => ());
        msg!(s.cb, "waitUntilCompleted" => ());
        assert_eq!(msg!(s.cb, "status" => usize), 4);
    }
}

fn packed(queue: Id, trial: u32) {
    let vk = [1, 3, 5, 7, 1_000_340_000, 1_000_340_001, 125, 37][trial as usize % 8];
    let bytes = match vk {
        1 => 1,
        125 | 37 => 4,
        _ => 2,
    };
    let (w, h, layers) = (1 + trial * 7 % 35, 1 + trial * 11 % 21, 1 + trial / 8 % 3);
    let row = w + trial % 4;
    let len = (row * h * layers * bytes) as usize + 256;
    let mut image = Image::new(vk, w, h, layers, 1);
    let input = shared(len);
    let output = shared(len);
    let mut want = vec![0xa5; len];
    for y in 0..h * layers {
        for x in 0..w * bytes {
            let byte = (trial * 119 + 127 * y + x * 31) as u8;
            want[128 + ((y * row * bytes + x) as usize)] =
                if vk == 125 && x % 4 == 3 { 0 } else { byte };
        }
    }
    unsafe {
        contents(&input).copy_from_nonoverlapping(want.as_ptr(), len);
        contents(&output).write_bytes(0xa5, len);
    }
    let mut s = issue(queue);
    image.transfer(from_mut(&mut s).cast(), &input, false, row);
    image.transfer(from_mut(&mut s).cast(), &output, true, row);
    complete(&mut s);
    let got = unsafe { std::slice::from_raw_parts(contents(&output), len) };
    if let Some(i) = got.iter().zip(&want).position(|(a, b)| a != b) {
        panic!(
            "roundtrip {trial}, format {vk}, byte {i}: got {}, expected {}",
            got[i], want[i]
        );
    }
}

fn clear_blit(queue: Id, trial: u32) {
    let vk = [98, 99, 100, 126][trial as usize % 4];
    let (w, h, layers) = (5 + trial * 7 % 16, 6 + trial * 11 % 13, 1 + trial / 4 % 2);
    let a = Image::new(vk, w, h, layers, 1);
    let mut b = Image::new(vk, w, h, layers, 1);
    let mut s = issue(queue);
    let bg = if vk >= 100 {
        0.25f32.to_bits()
    } else {
        0x8000_0000 + trial
    };
    let fg = if vk >= 100 {
        0.75f32.to_bits()
    } else {
        0xf100_0000 + trial * 123
    };
    clear(&mut s, &a, [0, 0, w, h, 0, layers], bg);
    let x1 = 1 + trial % (w - 1);
    let y1 = 1 + trial % (h - 1);
    let layer = (trial / 8) % layers;
    clear(&mut s, &a, [x1, y1, w, h, layer, 1], fg);
    let flip = (trial / 16) % 4;
    let offsets = [
        [
            if flip & 1 == 0 { 0 } else { w },
            if flip & 2 == 0 { 0 } else { h },
            0,
        ],
        [
            if flip & 1 == 0 { w } else { 0 },
            if flip & 2 == 0 { h } else { 0 },
            1,
        ],
    ];
    let plan = Blit {
        src: &a,
        dst: &b,
        filter: u32::from(vk == 100 && trial & 64 != 0),
        count: 1,
        source: a.subresource(),
        a: [[0; 3], a.extent],
        destination: b.subresource(),
        b: offsets,
    };
    unsafe { feo_vk_blit_image(from_mut(&mut s).cast(), &plan) };
    let n = (w * h * layers) as usize;
    let storage = shared(n * 4 + 256);
    b.transfer(from_mut(&mut s).cast(), &storage, true, w);
    complete(&mut s);
    let got = unsafe { std::slice::from_raw_parts(contents(&storage).add(128).cast::<u32>(), n) };
    for (i, &pixel) in got.iter().enumerate() {
        let x = i as u32 % w;
        let y = i as u32 / w % h;
        let sx = if flip & 1 != 0 { w - 1 - x } else { x };
        let sy = if flip & 2 != 0 { h - 1 - y } else { y };
        let want = if sx >= x1 && sy >= y1 && i as u32 / (w * h) == layer {
            fg
        } else {
            bg
        };
        assert_eq!(
            pixel,
            want,
            "clear/blit {trial} format {vk} layer={} ({x},{y})",
            i as u32 / (w * h)
        );
    }
}

fn resolve(queue: Id, trial: u32) {
    let vk = [37, 98, 99][trial as usize % 3];
    let (w, h) = (6 + trial % 23, 8 + trial * 7 % 17);
    let mut s = issue(queue);
    let a = Image::new(vk, w, h, 1, 4);
    let mut b = Image::new(vk, w, h, 1, 1);
    let value = if vk == 37 {
        1.0f32.to_bits()
    } else {
        0xa000_0000 + trial
    };
    clear(&mut s, &a, [0, 0, w, h, 0, 1], value);
    clear(&mut s, &b, [0, 0, w, h, 0, 1], 0);
    let margin = trial % 2;
    let command = Resolve {
        src: &a,
        dst: &b,
        count: 1,
        source: a.subresource(),
        a: [margin, margin, 0],
        destination: b.subresource(),
        b: [margin, margin, 0],
        size: [w - 2 * margin, h - 2 * margin, 1],
    };
    unsafe { feo_vk_resolve_image(from_mut(&mut s).cast(), &command) };
    let n = (w * h) as usize;
    let storage = shared(n * 4 + 256);
    b.transfer(from_mut(&mut s).cast(), &storage, true, w);
    complete(&mut s);
    let got = unsafe { std::slice::from_raw_parts(contents(&storage).add(128).cast::<u32>(), n) };
    for (i, &pixel) in got.iter().enumerate() {
        let x = i as u32 % w;
        let y = i as u32 / w;
        let bg = x < margin || x >= w - margin || y < margin || y >= h - margin;
        let want = if bg {
            0
        } else if vk == 37 {
            255
        } else {
            value
        };
        assert_eq!(pixel, want, "resolve {trial} format {vk} at ({x},{y})");
    }
}

fn depth_stencil(queue: Id, trial: u32) {
    let (w, h, layers) = (7 + trial % 14, 6 + trial * 7 % 19, 1 + trial % 2);
    let mut s = issue(queue);
    let mut image = Image::new(130, w, h, layers, 1);
    let clear_depth = 0.125f32.to_bits();
    let value_depth = 0.875f32.to_bits();
    let stencil = trial as u8;
    clear_planes(
        &mut s,
        &image,
        [0, 0, w, h, 0, layers],
        6,
        [clear_depth, stencil as u32],
        false,
    );
    let layer = (trial / 2) % layers;
    let x1 = 1 + trial % (w - 1);
    let y1 = 1 + trial % (h - 1);
    clear_planes(
        &mut s,
        &image,
        [(-2i32) as u32, 0, x1 + 2, h, layer, 1],
        4,
        [0, !stencil as u32],
        trial & 4 != 0,
    );
    clear_planes(
        &mut s,
        &image,
        [0, y1, w, h, layer, 1],
        2,
        [value_depth, 0],
        trial & 8 != 0,
    );
    let n = (w * h * layers) as usize;
    let depth = shared(n * 4 + 256);
    let mask = shared(n + 256);
    image.transfer_aspect(from_mut(&mut s).cast(), &depth, true, w, 2);
    image.transfer_aspect(from_mut(&mut s).cast(), &mask, true, w, 4);
    complete(&mut s);
    let z = unsafe { std::slice::from_raw_parts(contents(&depth).add(128).cast::<u32>(), n) };
    let m = unsafe { std::slice::from_raw_parts(contents(&mask).add(128), n) };
    for i in 0..n {
        let selected = i as u32 / (w * h) == layer;
        let change_z = selected && (i as u32 / w) % h >= y1;
        let change_s = selected && i as u32 % w < x1;
        assert_eq!(
            z[i],
            if change_z { value_depth } else { clear_depth },
            "depth at {i}, trial {trial}"
        );
        assert_eq!(
            m[i],
            if change_s { !stencil } else { stencil },
            "stencil at {i}, trial {trial}"
        );
    }
}

fn volume(queue: Id, trial: u32) {
    let (w, h, d) = (3 + trial % 19, 3 + trial * 7 % 13, 2 + trial % 4);
    let mut s = issue(queue);
    let mut image = Image::texture(98, [w, h, d], 1, 1);
    let bg = trial * 1009;
    let fg = !bg;
    clear_planes(&mut s, &image, [0, 0, w, h, 0, d], 1, [bg, 0], true);
    let plane = (trial / 4) % d;
    let x1 = 1 + trial % (w - 1);
    clear_planes(
        &mut s,
        &image,
        [x1, 0, w, h, plane, 1],
        1,
        [fg, 0],
        trial & 8 != 0,
    );
    let n = (w * h * d) as usize;
    let storage = shared(n * 4 + 256);
    image.transfer(from_mut(&mut s).cast(), &storage, true, w);
    complete(&mut s);
    let got = unsafe { std::slice::from_raw_parts(contents(&storage).add(128).cast::<u32>(), n) };
    for (i, &pixel) in got.iter().enumerate() {
        let selected = i as u32 / (w * h) == plane && i as u32 % w >= x1;
        assert_eq!(
            pixel,
            if selected { fg } else { bg },
            "volume at {i}, trial {trial}"
        );
    }
}

fn fan(queue: Id, trial: u32) {
    let width = if trial & 1 == 0 { 2 } else { 4 };
    let restart = trial & 2 != 0;
    let n = 3 + trial * 11 % 173;
    let marker = if width == 2 { 0xffff } else { u32::MAX };
    let input = shared(((n + 4) * width) as usize);
    let mut indices = Vec::new();
    for i in 0..n {
        let value = if restart && i % 11 == 5 {
            marker
        } else {
            (trial * 313 + i * 79) % 65535
        };
        indices.push(value);
        unsafe {
            let start = contents(&input).add(((i + 2) * width) as usize);
            start.copy_from_nonoverlapping(value.to_le_bytes().as_ptr(), width as usize);
        }
    }
    let mut expected = Vec::new();
    for run in indices.split(|&i| i == marker) {
        for j in 2..run.len() {
            expected.extend_from_slice(&[run[j - 1], run[j], run[0]]);
        }
    }
    let mut s = issue(queue);
    let index = Buffer {
        size: ((n + 4) * width) as u64,
        usage: 0,
        memory: input.0,
        offset: 0,
    };
    let mut pipe = [0u64; 80];
    pipe[50] = 1 | (u64::from(restart) << 32); // VkPipeline_T.fan, restart
    let mut command = [
        10,
        32,
        n,
        1 + trial % 7,
        2,
        trial.wrapping_neg(),
        trial * 17,
        0,
    ];
    s.pipe = pipe.as_mut_ptr().cast();
    s.ib = &index;
    s.index_size = width;
    s.command_end = command.as_mut_ptr().wrapping_add(8).cast();
    unsafe {
        vk_encode::fan_prepare(from_mut(&mut s).cast(), command.as_mut_ptr().cast());
        assert_eq!(s.fan_counts[0], 1);
        assert!(!s.fan_out.is_null());
        complete(&mut s);
        let p = msg!(s.fan_out,"contents" => *const u32);
        assert_eq!(
            std::slice::from_raw_parts(p, 5),
            [expected.len() as u32, command[3], 0, command[5], command[6]]
        );
        assert_eq!(
            std::slice::from_raw_parts(p.add(8), expected.len()),
            expected
        );
        free(s.fan_jobs);
        release(s.fan_out);
    }
}

fn main() {
    let queue = unsafe { checked(msg!(vk_device::device(), "newCommandQueue" => Id)) };
    for trial in 0..256 {
        pool(|| {
            packed(queue.0, trial);
            clear_blit(queue.0, trial);
            resolve(queue.0, trial);
            fan(queue.0, trial);
            depth_stencil(queue.0, trial);
            volume(queue.0, trial);
        });
        if trial % 64 == 63 {
            unsafe { vk_encode::teardown() };
        }
    }
    println!(
        "Metal Vulkan encoders passed 256 rounds each of buffer conversion, clear/blit, MSAA resolve, indexed fans, depth/stencil and 3D readbacks"
    );
}
