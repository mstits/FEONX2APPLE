//! Differential transfer checks and paired throughput samples on synthetic inputs.
#[path = "../layout.rs"]
mod layout;
mod parity;
#[path = "../texture.rs"]
mod texture;
use layout::{TexDesc, TexLayout, nvn_tex_layout};
use parity::Rng;
use std::{
    ffi::c_void,
    hint::black_box,
    ptr::{null, null_mut},
    time::Instant,
};

type D = *const TexDesc;
type Src = *const u8;
type Dst = *mut u8;
type Out = *mut u32;
type Visit = unsafe extern "C" fn(Src, usize, *mut c_void) -> i32;
parity::paired! {
    fn nvn_deswizzle_geom(d:D,level:u32,layer:u32,w:Out,h:Out,z:Out,base:*mut u64,th:Out,td:Out,bpb:Out) -> i32;
    fn nvn_swizzle(d:D,level:u32,layer:u32,src:Src,pitch:usize,dst:Dst) -> i32;
    fn nvn_deswizzle(d:D,level:u32,layer:u32,src:Src,dst:Dst,pitch:usize) -> i32;
    fn nvn_deswizzle_from(d:D,level:u32,layer:u32,src:Src,base:u64,dst:Dst,pitch:usize) -> i32;
    fn nvn_deswizzle_region(d:D,level:u32,layer:u32,src:Src,x:u32,y:u32,z:u32,w:u32,h:u32,nz:u32,dst:Dst,pitch:usize,image:usize) -> i32;
    fn nvn_bl_offset(x:u32,y:u32,z:u32,row:u32,rows:u32,th:u32,td:u32,order:i32) -> u64;
    fn nvn_deswizzle_visit(d:D,level:u32,layer:u32,src:Src,callback:Option<Visit>,ctx:*mut c_void) -> i32;
    fn nvn_deswizzle_pick(d:D,level:u32,layer:u32,src:Src,step:u32,dst:Dst,nx:u32,ny:u32) -> i32;
    fn nvn_deswizzle_tile(d:D,level:u32,x:u32,y:u32,src:Src,dst:Dst,pitch:usize,w:Out,h:Out) -> i32;
    fn nvn_deswizzle_tile_3d(d:D,level:u32,x:u32,y:u32,z:u32,src:Src,dst:Dst,pitch:usize,image:usize,w:Out,h:Out,nz:Out) -> i32;
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Visits {
    base: usize,
    count: usize,
    trace: usize,
    stop: usize,
}

unsafe extern "C" fn visit(p: Src, len: usize, data: *mut c_void) -> i32 {
    // SAFETY: the caller supplies a unique Visits for this synchronous walk.
    let v = unsafe { &mut *data.cast::<Visits>() };
    let off = p.addr().wrapping_sub(v.base);
    v.trace = v
        .trace
        .wrapping_mul(31)
        .wrapping_add(off.wrapping_mul(17))
        .wrapping_add(len);
    v.count += 1;
    i32::from(v.count == v.stop)
}
fn bytes(rng: &mut Rng, n: usize) -> Vec<u8> {
    (0..n).map(|_| rng.word() as u8).collect()
}

fn geometry(d: &TexDesc, level: u32, layer: u32) -> ([u32; 6], u64) {
    let mut out = [([0; 6], 0); 2];
    for (i, query) in [reference::nvn_deswizzle_geom, native::nvn_deswizzle_geom]
        .into_iter()
        .enumerate()
    {
        let ([w, h, z, th, td, bpb], base) = &mut out[i];
        // SAFETY: d and all output fields are live and disjoint.
        assert_eq!(
            unsafe { query(d, level, layer, w, h, z, base, th, td, bpb) },
            0
        );
    }
    assert_eq!(out[0], out[1], "geometry {d:?}");
    out[0]
}

fn compare(a: &mut [u8], b: &mut [u8], i: u32, kind: &str) {
    // Compare every byte, including alignment slop, pitch padding and tail guards.
    if a != b {
        let byte = a.iter().zip(b.iter()).position(|(x, y)| x != y).unwrap();
        panic!("trial {i} {kind} first difference at byte {byte}");
    }
    a.fill(0xcd);
    b.fill(0xcd);
}

fn trial(i: u32, rng: &mut Rng) {
    let d = TexDesc {
        target: [1, 2, 4][(i % 3) as usize],
        format: [1, 10, 0x19, 0x25, 0x29, 0x42, 0x4d, 0x50, 0x8b][(rng.word() % 9) as usize],
        flags: if i & 4 != 0 { 0x20 } else { 0 },
        gob_order: (i & 1) as u16,
        width: 1 + rng.word() % 483,
        height: 1 + rng.word() % 189,
        depth: 1 + rng.word() % 5,
        levels: 1 + rng.word() % 4,
        pkg_layout: if i & 8 != 0 {
            1 + (rng.word() % 4) as u16
        } else {
            0
        },
        ..TexDesc::default()
    };
    let mut layout = TexLayout::default();
    unsafe { nvn_tex_layout(&d, &mut layout) };
    let level = rng.word() % d.levels;
    let layer = rng.word() % layout.layers;
    let ([w, h, nz, th, td, bpb], base) = geometry(&d, level, layer);
    let pitch = (w + rng.word() % 25) as usize;
    let image = pitch * h as usize;
    let lin_len = image * nz as usize + 48;
    let storage = layout.size as usize + 48;
    let size = lin_len.max(storage).max(65536 + 48);
    let source = bytes(rng, storage);
    let src = source.as_ptr();
    let linear = bytes(rng, lin_len);
    let mut a = vec![0xcd; size];
    let mut b = a.clone();
    // SAFETY: the padded allocations accommodate both the full storage layout
    // and pitched linear image, including unaligned starts and one full tile.
    unsafe {
        assert_eq!(
            reference::nvn_swizzle(
                &d,
                level,
                layer,
                linear[1..].as_ptr(),
                pitch,
                a[3..].as_mut_ptr()
            ),
            0
        );
        assert_eq!(
            native::nvn_swizzle(
                &d,
                level,
                layer,
                linear[1..].as_ptr(),
                pitch,
                b[3..].as_mut_ptr()
            ),
            0
        );
        compare(&mut a, &mut b, i, "swizzle");
        assert_eq!(
            reference::nvn_deswizzle(&d, level, layer, src.add(1), a[3..].as_mut_ptr(), pitch),
            0
        );
        assert_eq!(
            native::nvn_deswizzle(&d, level, layer, src.add(1), b[3..].as_mut_ptr(), pitch),
            0
        );
        compare(&mut a, &mut b, i, "deswizzle");
        let sub = source[base as usize..].as_ptr();
        assert_eq!(
            reference::nvn_deswizzle_from(&d, level, layer, sub, base, a.as_mut_ptr(), pitch),
            0
        );
        assert_eq!(
            native::nvn_deswizzle_from(&d, level, layer, sub, base, b.as_mut_ptr(), pitch),
            0
        );
        compare(&mut a, &mut b, i, "subresource");
        let (x, y, z) = (rng.word() % w, rng.word() % h, rng.word() % nz);
        let (rw, rh, rz) = (
            1 + rng.word() % (w - x),
            1 + rng.word() % (h - y),
            1 + rng.word() % (nz - z),
        );
        assert_eq!(
            reference::nvn_deswizzle_region(
                &d,
                level,
                layer,
                src,
                x,
                y,
                z,
                rw,
                rh,
                rz,
                a.as_mut_ptr(),
                pitch,
                image
            ),
            0
        );
        assert_eq!(
            native::nvn_deswizzle_region(
                &d,
                level,
                layer,
                src,
                x,
                y,
                z,
                rw,
                rh,
                rz,
                b.as_mut_ptr(),
                pitch,
                image
            ),
            0
        );
        compare(&mut a, &mut b, i, "region");
        let order = i32::from(d.gob_order);
        assert_eq!(
            reference::nvn_bl_offset(x, y, z, w, h, th, td, order),
            native::nvn_bl_offset(x, y, z, w, h, th, td, order)
        );
        let mut first = Visits {
            base: src.addr(),
            count: 0,
            trace: 0,
            stop: (i % 7) as usize,
        };
        let mut second = first;
        assert_eq!(
            reference::nvn_deswizzle_visit(
                &d,
                level,
                layer,
                src,
                Some(visit),
                (&raw mut first).cast()
            ),
            native::nvn_deswizzle_visit(
                &d,
                level,
                layer,
                src,
                Some(visit),
                (&raw mut second).cast()
            )
        );
        assert_eq!(first, second);
        let step = 1 + rng.word() % 7;
        let (nx, ny) = (w / bpb / step + 1, h / step + 1);
        // Include the extra edge sample only if the clamped grid fits.
        if (nx * ny * bpb) as usize <= size {
            assert_eq!(
                reference::nvn_deswizzle_pick(&d, level, layer, src, step, a.as_mut_ptr(), nx, ny),
                native::nvn_deswizzle_pick(&d, level, layer, src, step, b.as_mut_ptr(), nx, ny)
            );
            compare(&mut a, &mut b, i, "sample grid");
        }
        if th + td <= 7 {
            let tile = bytes(rng, 65536);
            let tw = 8192 >> (th + td);
            let plane = tw * (8 << th);
            let (tx, ty, tz) = (x / tw, y / (8 << th), z / (1 << td));
            let (mut aw, mut ah, mut az, mut bw, mut bh, mut bz) = (0, 0, 0, 0, 0, 0);
            let (s, p, t) = (tile.as_ptr(), tw as usize, plane as usize);
            if d.target == 2 {
                assert_eq!(
                    reference::nvn_deswizzle_tile_3d(
                        &d,
                        level,
                        tx,
                        ty,
                        tz,
                        s,
                        a.as_mut_ptr(),
                        p,
                        t,
                        &mut aw,
                        &mut ah,
                        &mut az
                    ),
                    0
                );
                assert_eq!(
                    native::nvn_deswizzle_tile_3d(
                        &d,
                        level,
                        tx,
                        ty,
                        tz,
                        s,
                        b.as_mut_ptr(),
                        p,
                        t,
                        &mut bw,
                        &mut bh,
                        &mut bz
                    ),
                    0
                );
            } else {
                assert_eq!(
                    reference::nvn_deswizzle_tile(
                        &d,
                        level,
                        tx,
                        ty,
                        s,
                        a.as_mut_ptr(),
                        p,
                        &mut aw,
                        &mut ah
                    ),
                    0
                );
                assert_eq!(
                    native::nvn_deswizzle_tile(
                        &d,
                        level,
                        tx,
                        ty,
                        s,
                        b.as_mut_ptr(),
                        p,
                        &mut bw,
                        &mut bh
                    ),
                    0
                );
            }
            assert_eq!((aw, ah, az), (bw, bh, bz));
            compare(&mut a, &mut b, i, "tile");
        }
    }
}

// Exercise every sample width, the scalar tail, and both sides of the
// strip boundaries. Oversized grids deliberately repeat the clamped edge.
fn pick_grids(rng: &mut Rng) {
    let mut trial = 0;
    for format in [1, 5, 0x25, 0x41, 0x4b, 0x4d, 0x4f] {
        for gob_order in 0..=1 {
            let d = TexDesc {
                target: 4,
                format,
                width: 515,
                height: 143,
                levels: 3,
                depth: 2,
                gob_order,
                ..TexDesc::default()
            };
            let mut layout = TexLayout::default();
            unsafe { nvn_tex_layout(&d, &mut layout) };
            let storage = bytes(rng, layout.size as usize + 16);
            for step in [1, 3, 8, 32] {
                for nx in [
                    1, 2, 3, 4, 5, 6, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 255, 256, 257,
                ] {
                    let ny = 1 + rng.word() % 39;
                    let level = rng.word() % d.levels;
                    let layer = rng.word() % layout.layers;
                    let len = (nx * ny * layout.bpb) as usize;
                    let input = storage[(rng.word() % 16) as usize..].as_ptr();
                    let offset = (rng.word() % 16) as usize;
                    let mut a = vec![0xcd; len + 32];
                    let mut b = a.clone();
                    for (pick, out) in [reference::nvn_deswizzle_pick, native::nvn_deswizzle_pick]
                        .into_iter()
                        .zip([&mut a, &mut b])
                    {
                        let dst = out[offset..].as_mut_ptr();
                        // SAFETY: both buffers cover the complete grid at any
                        // tested start offset and the source covers all mips.
                        assert_eq!(
                            unsafe { pick(&d, level, layer, input, step, dst, nx, ny) },
                            0
                        );
                    }
                    compare(&mut a, &mut b, trial, "stand-in grid");
                    trial += 1;
                }
            }
        }
    }
    println!("{trial} stand-in texture grids matched");
}

fn invalid() {
    use native::*;
    let mut d = TexDesc {
        target: 1,
        format: 0x25,
        width: 32,
        height: 32,
        levels: 1,
        ..TexDesc::default()
    };
    let mut input = [0u8; 4096];
    let mut output = [0u8; 4096];
    let src = input.as_mut_ptr();
    let dst = output.as_mut_ptr();
    let (mut w, mut h) = (1, 1);
    // These cases exercise the Rust entry points' null, overlap and overflow
    // guards. They must return before dereferencing a rejected span.
    unsafe {
        assert_eq!(nvn_deswizzle(&d, 0, 0, src, dst, usize::MAX), -1);
        assert_eq!(nvn_deswizzle(&d, 0, 0, null(), dst, 128), -1);
        assert_eq!(nvn_deswizzle(null(), 0, 0, src, dst, 128), -1);
        assert_eq!(
            nvn_deswizzle_region(&d, 0, 0, src, u32::MAX, 0, 0, 9, 3, 1, dst, 128, 0),
            -1
        );
        assert_eq!(nvn_deswizzle_from(&d, 0, 0, src, 1, dst, 128), -1);
        assert_eq!(nvn_deswizzle_visit(&d, 0, 0, src, None, null_mut()), -1);
        assert_eq!(
            nvn_deswizzle_tile(&d, 0, u32::MAX, 0, src, dst, 128, &mut w, &mut h),
            0
        );
        assert_eq!((w, h), (0, 0));
        assert_eq!(nvn_bl_offset(0, 0, 0, 32, 8, 32, 0, 0), u64::MAX);
        assert_eq!(
            nvn_bl_offset(0, 0, u32::MAX, u32::MAX, u32::MAX, 15, 15, 0),
            u64::MAX
        );
        assert_eq!(nvn_deswizzle(&d, 0, 0, src, src, 128), -1);
        assert_eq!(nvn_swizzle(&d, 0, 0, src, 128, src.add(32)), -1);
        assert_eq!(
            nvn_deswizzle_pick(&d, 0, 0, src, 1, dst, u32::MAX, u32::MAX),
            -1
        );
        assert_eq!(nvn_deswizzle_pick(&d, 0, 0, src, 0, dst, 1, 1), -1);
        assert_eq!(nvn_deswizzle_pick(&d, 0, 0, src, 1, dst, 0, 1), 0);
        assert_eq!(nvn_deswizzle_pick(&d, 0, 0, src, 1, dst, 1, 0), 0);
        assert_eq!(nvn_deswizzle_pick(&d, 0, 0, src, 1, src.add(8), 1, 1), -1);
        let bad = std::ptr::without_provenance_mut(usize::MAX - 32);
        assert_eq!(nvn_deswizzle(&d, 0, 0, bad, dst, 128), -1);
        assert_eq!(nvn_deswizzle(&d, 0, 0, src, bad, 128), -1);
        d.target = 2;
        d.depth = 2;
        for image in [63, usize::MAX] {
            assert_eq!(
                nvn_deswizzle_region(&d, 0, 0, src, 0, 0, 0, 16, 4, 2, dst, 16, image),
                -1
            );
        }
        d.levels = u32::MAX;
        assert_eq!(nvn_deswizzle(&d, 0, 0, src, dst, 128), -1);
    }
}

fn bench(width: u32, height: u32, order: u16, rng: &mut Rng) {
    const N: usize = 200;
    let d = TexDesc {
        target: 1,
        format: 0x25,
        width,
        height,
        levels: 1,
        gob_order: order,
        ..TexDesc::default()
    };
    let mut layout = TexLayout::default();
    unsafe { nvn_tex_layout(&d, &mut layout) };
    let src = bytes(rng, layout.size as usize);
    let mut dst = vec![0u8; (width * height * 4) as usize];
    let variants = black_box([reference::nvn_deswizzle, native::nvn_deswizzle]);
    let mut samples = [[0.0; N]; 2];
    let mut expected = Vec::new();
    for i in 0..N + 8 {
        for j in 0..2 {
            let k = (i + j) % 2;
            let before = Instant::now();
            // SAFETY: both buffers cover one full RGBA8 image and never overlap.
            let status = unsafe {
                variants[k](&d, 0, 0, src.as_ptr(), dst.as_mut_ptr(), width as usize * 4)
            };
            let elapsed = before.elapsed();
            assert_eq!(status, 0);
            if i >= 8 {
                samples[k][i - 8] = elapsed.as_secs_f64() * 1e6;
            }
            if i == 0 {
                if k == 0 {
                    expected.clone_from(&dst);
                } else {
                    assert!(expected == dst);
                }
                dst.fill(0);
            }
        }
    }
    for times in &mut samples {
        times.sort_unstable_by(f64::total_cmp);
    }
    let [c, rust] = samples.map(|v| v[N / 2]);
    println!(
        "RGBA8 {width}x{height} order {order}, {N} paired iterations, median C {c:.2} us, Rust {rust:.2} us, {:.2}x",
        c / rust
    );
}

fn main() {
    invalid();
    let mut rng = Rng(0x01767912);
    for i in 0..400 {
        trial(i, &mut rng);
    }
    println!("400 deterministic texture transfer trials passed");
    pick_grids(&mut Rng(0x72b9330d));
    for (width, height, order) in [
        (1920, 1080, 0),
        (1920, 1080, 1),
        (1024, 1024, 0),
        (253, 129, 1),
    ] {
        bench(width, height, order, &mut rng);
    }
}
