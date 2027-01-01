// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Differential replay of pending alias publications, copy extents, array
//! and volume blits, deferred clear removal, and reflected shader bindings.
use super::*;

unsafe extern "C" {
    fn pin_write(t: &Texture, flags: u32, level: u32, bar: u64);
    fn pin_flush(pass: i32, draws: u64, start: u64, out: *mut u64) -> usize;
    fn pin_clip(r: *const Region, bc: i32, first: u32, layers: usize, out: &mut [usize; 5]);
    fn pin_plain(c: &CopyCommand) -> i32;
    fn pin_overwrite(c: &CopyCommand, sl: u32, dl: u32, dz: u32, out: &mut [u32; 4]);
    fn pin_blits(c: &CopyCommand, sz: u32, dz: u32, s3: i32, d3: i32, out: *mut u64) -> usize;
    fn pin_handles(
        b: &mut Binding,
        stage: i32,
        tex: *const u64,
        ubo: *const Buffer,
        out: *mut i32,
        mask: &mut u8,
    ) -> i32;
}

fn texture(id: u32, storage: u32) -> Texture {
    Texture {
        magic: MaybeUninit::uninit(),
        desc: TexDesc {
            target: 1,
            width: 63 + id,
            height: 84 + storage,
            format: 7,
            samples: 1,
            ..TexDesc::default()
        },
        layout: MaybeUninit::uninit(),
        mem: (0x1000 + storage as usize * 128) as Memory,
        pool: null(),
        storage: MaybeUninit::uninit(),
        serial: u64::from(id) + 1,
    }
}

struct Random(u32);
impl Random {
    fn next(&mut self, n: u32) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x % n
    }
}

fn queues(rng: &mut Random) {
    let t = texture(0, 0);
    let mut pairs = [const { MaybeUninit::<PairPending>::uninit() }; 16].map(|_| PairPending {
        written: t,
        other: t,
        levels: 0,
    });
    let mut plain = [Pending {
        texture: t,
        barrier: 0,
        rt: 0,
        cleared: 0,
        zero: 0,
    }; 64];
    let mut reference = [0; 4096];
    let mut actual = Vec::new();
    for step in 0..512 {
        let (mut n, mut m) = (0, 0);
        let pool = 1 + rng.next(35);
        for i in 0..rng.next(152) {
            let t = texture(rng.next(pool), rng.next(3));
            let bits = rng.next(8);
            let level = rng.next(37);
            let barrier = u64::from(i) + u64::from(rng.next(3)) * 0x1000_0000;
            unsafe { pin_write(&t, bits, level, barrier) };
            let item = Pending {
                texture: t,
                barrier,
                rt: bits as u8 & 1,
                cleared: (bits >> 1) as u8 & 1,
                zero: (bits >> 2) as u8 & 1,
            };
            queue_plain(&mut plain, &mut n, item);
            if level < 32 {
                queue_pair(&mut pairs, &mut m, &t, t, level);
            }
        }
        let pass = rng.next(2) as i32;
        let draws = u64::from(rng.next(2));
        let start = 0x8000_0000_0000 + step;
        let count = unsafe { pin_flush(pass, draws, start, reference.as_mut_ptr()) };
        actual.clear();
        for p in &plain[..n as usize] {
            if let Some((clear, zero, bar)) = p.publication(pass != 0 && draws == 0, start) {
                actual.extend([
                    p.texture.serial,
                    p.texture.mem as u64,
                    clear as u64,
                    zero as u64,
                    bar,
                ]);
            }
        }
        for p in &pairs[..m as usize] {
            let mut levels = p.levels;
            while levels != 0 {
                actual.extend([
                    p.written.serial,
                    p.written.mem as u64,
                    0,
                    0,
                    u64::from(levels.trailing_zeros()),
                ]);
                levels &= levels - 1;
            }
        }
        assert_eq!(
            &reference[..count],
            actual.as_slice(),
            "pending round {step}"
        );
    }
}

fn copies(rng: &mut Random) {
    let mut raw = [0; 1024];
    let mut actual = Vec::new();
    for step in 0..4096 {
        let mut src = texture(step, 1);
        let mut dst = texture(step, 2);
        dst.desc.target = if rng.next(6) == 0 { 2 } else { 1 };
        if rng.next(5) == 0 {
            dst.desc.format = 0x43
        }
        src.desc.samples = 1 + rng.next(2) as i32;
        let sl = Subresource {
            level: rng.next(9),
            slice: rng.next(16),
        };
        let dl = Subresource {
            level: rng.next(9),
            slice: rng.next(16),
        };
        let mut sr = Region {
            x: rng.next(16) as i32 - 1,
            y: rng.next(15) as i32 - 1,
            z: rng.next(12) as i32,
            width: rng.next(73) as i32 - 1,
            height: rng.next(55) as i32 - 1,
            depth: rng.next(11) as i32 - 1,
        };
        let mut dr = sr;
        match step % 5 {
            0 => {
                dr = Region::whole(extent(&dst, dl.level));
                sr = dr;
            }
            1 => dr.x += 1,
            2 => dr.depth += 1,
            3 => dr.width += 1,
            _ => dr.z += 3,
        }
        let flags = [0, 2, RESOLVE, 1, 4, 8, 12, 3, 0][rng.next(9) as usize];
        let c = CopyCommand {
            src: &src,
            dst: &dst,
            sv: MaybeUninit::uninit(),
            dv: MaybeUninit::uninit(),
            has_sv: 0,
            has_dv: 0,
            sr,
            dr,
            flags,
        };
        let bc = rng.next(2) != 0;
        let first = rng.next(5);
        let layers = 1 + rng.next(16) as usize;
        let region = if rng.next(8) == 0 { None } else { Some(&sr) };
        let mut clipping = [0; 5];
        unsafe {
            pin_clip(
                region.map_or(null(), ptr::from_ref),
                i32::from(bc),
                first,
                layers,
                &mut clipping,
            )
        };
        let clipped = Blocks::written(region.copied(), bc, first, layers).map_or([0; 5], |b| {
            [
                b.src[0],
                b.src[1],
                b.extent[0],
                b.extent[1],
                b.count as usize,
            ]
        });
        assert_eq!(clipped, clipping, "block round {step}");
        assert_eq!(
            c.block_copy().is_some(),
            unsafe { pin_plain(&c) } != 0,
            "raw alias round {step}"
        );
        let mut overwrite = [0; 4];
        unsafe { pin_overwrite(&c, sl.level, dl.level, dl.slice, &mut overwrite) };
        let plan = c
            .overwrite(&src, &dst, sl, dl)
            .map_or([0; 4], |p| [1, p.start, p.end, u32::from(p.stencil)]);
        assert_eq!(plan, overwrite, "lazy clear round {step}");
        let (s3, d3) = (step & 1 != 0, step & 2 != 0);
        let count = unsafe {
            pin_blits(
                &c,
                sl.slice,
                dl.slice,
                i32::from(s3),
                i32::from(d3),
                raw.as_mut_ptr(),
            )
        };
        actual.clear();
        c.blits(sl.slice, dl.slice, s3, d3, |op| {
            for Triple(x, y, z) in [op.from, op.to, op.extent] {
                actual.extend([x as u64, y as u64, z as u64])
            }
            actual.extend([op.src_slice as u64, op.dst_slice as u64]);
        });
        assert_eq!(&raw[..count], actual.as_slice(), "volume round {step}");
    }
}

// Supply identical synthetic handles to both walks, with holes and
// high bits. An out-of-range table read changes the trace.
#[unsafe(no_mangle)]
extern "C-unwind" fn bound_tex(st: i32, reg: i32) -> u64 {
    (st * 1024 + reg + 1) as u64
}
#[unsafe(no_mangle)]
extern "C-unwind" fn bound_img(st: i32, reg: i32) -> u64 {
    bound_tex(st, reg) + 313
}
#[unsafe(no_mangle)]
extern "C-unwind" fn bound_handle(h: u64) -> u64 {
    if h == 0 { 0 } else { h + 51 }
}
#[unsafe(no_mangle)]
extern "C-unwind" fn bound_tex_id(h: u64) -> i32 {
    if h == 0 { -1 } else { (h & 0xfffff) as i32 }
}
#[unsafe(no_mangle)]
extern "C-unwind" fn ubo_tex_id(h: u32) -> i32 {
    bound_tex_id(u64::from(h)) + 1
}
#[unsafe(no_mangle)]
extern "C-unwind" fn ubo_bind_handle(st: i32, b: &Binding) -> u32 {
    ubo_handle(st, i32::from(b.reg), i32::from(b.offset)) | 0x40000
}
#[unsafe(no_mangle)]
extern "C-unwind" fn ubo_handle(st: i32, reg: i32, off: i32) -> u32 {
    (st * 8192 + reg * 1024 + off) as u32
}
#[unsafe(no_mangle)]
extern "C-unwind" fn push_handle(st: i32, off: i32) -> u32 {
    ubo_handle(st, 37, off)
}
#[unsafe(no_mangle)]
extern "C-unwind" fn c2_handle(st: i32, off: u32) -> u64 {
    u64::from(ubo_handle(st, 128, off as i32))
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn ubo_read(
    st: i32,
    reg: i32,
    off: i32,
    n: usize,
    out: *mut c_void,
) -> i32 {
    assert!(n <= 4096 && n.is_multiple_of(8));
    for i in 0..n / 8 {
        let word = if i % 9 == 0 {
            0
        } else {
            ubo_handle(st, reg, off + (8 * i) as i32)
        };
        unsafe {
            out.cast::<u64>()
                .add(i)
                .write_unaligned(u64::from(word) | 1 << 48)
        }
    }
    1
}

fn bindings(rng: &mut Random) {
    let ops = Readers {
        bound_tex,
        bound_img,
        bound_handle,
        bound_id: bound_tex_id,
        uniform_bind: ubo_bind_handle,
        uniform: ubo_handle,
        uniform_id: ubo_tex_id,
        push: push_handle,
        c2: c2_handle,
        read_uniform: ubo_read,
    };
    let mut reference = [0; 8192];
    let mut actual = Vec::new();
    for step in 0..4096 {
        let st = rng.next(6) as i32;
        let mut b = Binding {
            kind: [3, 4, 13, 17, 19, 22, 24, 30, 43, 45, 15, 13][step % 12],
            write: u8::from(rng.next(4) == 0),
            texture_type: if rng.next(8) == 0 { 1 } else { 2 },
            pixel: rng.next(8) as u8,
            reg: rng.next(20) as u16,
            aid: 0,
            offset: rng.next(8192) as u16,
            count: if step % 12 == 11 {
                0
            } else {
                rng.next(164) as u16
            },
            extra: MaybeUninit::uninit(),
            atomic: u8::from(rng.next(4) == 0),
            tail: MaybeUninit::uninit(),
        };
        let textures: [u64; 256] = std::array::from_fn(|_| {
            if rng.next(3) == 0 {
                0
            } else {
                u64::from(rng.next(0xffffff))
            }
        });
        let buffers: [Buffer; 16] = std::array::from_fn(|i| Buffer {
            stage: st,
            index: i as i32,
            address: if rng.next(9) == 0 { 0 } else { 0x8000 },
            bytes: u64::from(rng.next(89000)),
        });
        let mut mask = 0;
        let n = unsafe {
            pin_handles(
                &mut b,
                st,
                textures.as_ptr(),
                buffers.as_ptr(),
                reference.as_mut_ptr(),
                &mut mask,
            )
        };
        let stage = Stage {
            bindings: &b,
            indices: null(),
            buffers: buffers.as_ptr(),
            textures: textures.as_ptr(),
            count: 1,
            stage: st,
        };
        actual.clear();
        let got = unsafe {
            stage.handles(&b, &ops, |id| {
                if id >= 0 {
                    actual.push(id)
                }
            })
        };
        assert_eq!(mask, got, "bindless round {step}");
        assert_eq!(
            &reference[..n as usize],
            actual.as_slice(),
            "binding round {step}"
        );
    }
}

pub fn run() {
    if std::env::args().nth(1).as_deref() == Some("--metal") {
        metal();
        return;
    }
    let mut random = Random(0x94e1_db23);
    queues(&mut random);
    copies(&mut random);
    bindings(&mut random);
    masks();
    stamps();
    println!(
        "Metal alias parity passed 512 queue traces, 4096 block/copy/clear traces, 4096 shader binding traces, 4096 pool masks and 512 Foundation stamp checks"
    );
}
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

fn stamps() {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let cls = objc_getClass(c"NSObject".as_ptr());
        assert!(!cls.is_null());
        for generation in 1..=512 {
            let a = Owned(send!(cls,c"new";Id));
            let b = Owned(send!(cls,c"new";Id));
            let c = Owned(send!(cls,c"new";Id));
            let stamp = Stamp {
                mem: a.0.cast(),
                generation,
            };
            stamp.put(a.0, false, false);
            assert_eq!(Stamp::get(a.0), None);
            let local = objc_autoreleasePoolPush();
            stamp.put(a.0, true, false);
            mark(a.0, b.0);
            objc_autoreleasePoolPop(local);
            assert_eq!(Stamp::get(a.0), Some(stamp));
            assert!(paired(a.0, b.0) && paired(b.0, a.0));
            stamp.put(b.0, true, true);
            let changed = Stamp {
                mem: c.0.cast(),
                generation: generation + 1,
            };
            changed.put(a.0, false, false);
            mark(a.0, c.0);
            assert_eq!(Stamp::get(a.0), Some(changed));
            assert_eq!(Stamp::get(b.0), Some(stamp));
            assert!(paired(a.0, c.0) && !paired(a.0, b.0));
        }
        objc_autoreleasePoolPop(pool);
    }
}

unsafe extern "C" {
    fn pin_selected(mask: u8, pf: i32, seen: i32, image: i32) -> i32;
}
fn masks() {
    for mask in 0..=255 {
        for class in 0..4 {
            for seen in [false, true] {
                for image in [false, true] {
                    let actual = selected(mask, class, seen, image);
                    let expected = unsafe {
                        pin_selected(mask, i32::from(class), i32::from(seen), i32::from(image))
                    };
                    assert_eq!(actual, expected != 0);
                }
            }
        }
    }
}

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
}

#[repr(C)]
struct Area(Triple, Triple);

unsafe extern "C-unwind" fn metal_copy(
    encoder: Id,
    src: Id,
    slice: usize,
    level: usize,
    origin: Triple,
    size: Triple,
    dst: Id,
    target: usize,
    mip: usize,
    at: Triple,
) {
    unsafe {
        send!(encoder,c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
            Id=>src,usize=>slice,usize=>level,Triple=>origin,Triple=>size,Id=>dst,usize=>target,usize=>mip,Triple=>at;());
    }
}

// Exercise the same Blit::encode on a real encoder with shared synthetic
// textures. Check untouched texels as well as the subregion on every plane.
struct Surface {
    object: Owned,
    wh: [usize; 2],
    volume: bool,
    mip: usize,
}
impl Surface {
    unsafe fn new(device: Id, wh: [usize; 2], volume: bool, mip: usize) -> Self {
        unsafe {
            let descriptor =
                Owned(send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),c"new";Id));
            send!(descriptor.0,c"setTextureType:",usize=>if volume{7}else{3};());
            send!(descriptor.0,c"setPixelFormat:",usize=>70;());
            send!(descriptor.0,c"setStorageMode:",usize=>0;());
            send!(descriptor.0,c"setUsage:",usize=>17;());
            send!(descriptor.0,c"setWidth:",usize=>wh[0]<<mip;());
            send!(descriptor.0,c"setHeight:",usize=>wh[1]<<mip;());
            send!(descriptor.0,c"setMipmapLevelCount:",usize=>mip+1;());
            if volume {
                send!(descriptor.0,c"setDepth:",usize=>6<<mip;())
            } else {
                send!(descriptor.0,c"setArrayLength:",usize=>6;())
            }
            let object = Owned(send!(device,c"newTextureWithDescriptor:",Id=>descriptor.0;Id));
            assert!(!object.0.is_null());
            assert_eq!(format(object.0), 70);
            assert_eq!(samples(object.0), 1);
            assert_eq!(levels(object.0), mip + 1);
            assert_eq!(layers(object.0), if volume { 1 } else { 6 });
            assert_ne!(usage(object.0) & PF_VIEW, 0);
            assert_eq!(size(object.0, mip as u32), wh);
            let view = Owned(send!(object.0,c"newTextureViewWithPixelFormat:",usize=>71;Id));
            assert!(!view.0.is_null());
            assert_eq!(root(view.0).0, object.0);
            Self {
                object,
                wh,
                volume,
                mip,
            }
        }
    }
    unsafe fn transfer(&self, pixels: &mut [u32], writing: bool) {
        let [w, h] = self.wh;
        assert_eq!(pixels.len(), w * h * 6);
        for (z, buf) in pixels.chunks_exact_mut(w * h).enumerate() {
            let layer = if self.volume { 0 } else { z };
            let origin = Triple(0, 0, if self.volume { z } else { 0 });
            let region = Area(origin, Triple(w, h, 1));
            unsafe {
                if writing {
                    send!(self.object.0,c"replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:",
                        Area=>region,usize=>self.mip,usize=>layer,*const u32=>buf.as_ptr(),usize=>4*w,usize=>4*w*h;());
                } else {
                    send!(self.object.0,c"getBytes:bytesPerRow:bytesPerImage:fromRegion:mipmapLevel:slice:",
                        *mut u32=>buf.as_mut_ptr(),usize=>4*w,usize=>4*w*h,Area=>region,usize=>self.mip,usize=>layer;());
                }
            }
        }
    }
}

fn metal() {
    unsafe {
        let outer = objc_autoreleasePoolPush();
        let dev = Owned(MTLCreateSystemDefaultDevice());
        assert!(!dev.0.is_null(), "Metal device unavailable");
        let queue = Owned(send!(dev.0,c"newCommandQueue";Id));
        assert!(!queue.0.is_null());
        for i in 0..256 {
            let pool = objc_autoreleasePoolPush();
            let w = 16 + i % 17;
            let h = 8 + i / 7 % 13;
            let src = Surface::new(dev.0, [w, h], i & 1 != 0, i / 3 % 2);
            let dst = Surface::new(dev.0, [w, h], i & 2 != 0, i / 5 % 2);
            let mut a: Vec<u32> = (0..w * h * 6)
                .map(|v| ((v + 1) as u32).wrapping_mul(0x5f0d_ab27))
                .collect();
            let mut b = vec![0; w * h * 6];
            src.transfer(&mut a, true);
            dst.transfer(&mut b, true);
            let nz = 1 + i % 3;
            let sr = Region {
                x: (i % 3) as i32,
                y: 1,
                z: 1,
                width: (w - 4) as i32,
                height: (h - 2) as i32,
                depth: nz as i32,
            };
            let dr = Region {
                x: 1,
                y: (i / 3 % 3) as i32,
                z: 2,
                ..sr
            };
            let c = CopyCommand {
                src: null(),
                dst: null(),
                sv: MaybeUninit::uninit(),
                dv: MaybeUninit::uninit(),
                has_sv: 0,
                has_dv: 0,
                sr,
                dr,
                flags: 0,
            };
            let cmd = send!(queue.0,c"commandBuffer";Id);
            let encoder = send!(cmd,c"blitCommandEncoder";Id);
            c.blits(1, 1, src.volume, dst.volume, |op| {
                op.encode(
                    metal_copy,
                    encoder,
                    src.object.0,
                    src.mip as u32,
                    dst.object.0,
                    dst.mip as u32,
                )
            });
            send!(encoder,c"endEncoding";());
            send!(cmd,c"commit";());
            send!(cmd,c"waitUntilCompleted";());
            assert_eq!(
                send!(cmd,c"status";usize),
                4,
                "Metal command failed in case {i}"
            );
            dst.transfer(&mut b, false);
            let (from, to) = (1 + usize::from(!src.volume), 2 + usize::from(!dst.volume));
            let mut expected = vec![0; b.len()];
            for z in 0..nz {
                for y in 0..h - 2 {
                    let first = ((from + z) * h + y + 1) * w + sr.x as usize;
                    let target = ((to + z) * h + y + dr.y as usize) * w + 1;
                    expected[target..target + w - 4].copy_from_slice(&a[first..first + w - 4]);
                }
            }
            if let Some(pos) = expected.iter().zip(b.iter()).position(|(x, y)| x != y) {
                panic!(
                    "Metal copy {i} pixel {pos}: {:?} vs {:?}",
                    expected[pos], b[pos]
                );
            }
            objc_autoreleasePoolPop(pool);
        }
        objc_autoreleasePoolPop(outer);
    }
    println!(
        "Metal hardware passed 256 mixed array and volume copies including view roots and mip offsets"
    );
}
