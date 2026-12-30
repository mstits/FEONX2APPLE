// SPDX-License-Identifier: MIT
//! Rust Metal validation of the installed host against the pinned CPU oracle.
//! Includes the fixtures from t_deswz_gpu, both GOB orders and Metal 4 paging.
#![cfg(target_os = "macos")]

use anyhow::{Context, Result, ensure};
use libloading::{Library, Symbol};
use objc2::{
    rc::{Retained, autoreleasepool},
    runtime::ProtocolObject as Obj,
};
use objc2_metal::*;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    ptr::NonNull,
    slice,
    time::Instant,
};

const R8: i32 = 1;
const RGBA8: i32 = 0x25;
const RGBA16F: i32 = 0x29;
const RGBA32F: i32 = 0x2e;
const RGB5A1: i32 = 0x3b;
const DXT1: i32 = 0x42;
const DXT3: i32 = 0x43;
const BC7: i32 = 0x4d;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct Desc {
    target: i32,
    format: i32,
    flags: i32,
    samples: i32,
    width: u32,
    height: u32,
    depth: u32,
    levels: u32,
    stride: u32,
    pkg_layout: u16,
    gob_order: u16,
}

fn texture(target: i32, format: i32, width: u32, height: u32, depth: u32, levels: u32) -> Desc {
    Desc {
        target,
        format,
        width,
        height,
        depth,
        levels,
        ..Desc::default()
    }
}

#[repr(C)]
#[derive(Default, Debug, PartialEq)]
struct Layout {
    size: u64,
    layer_size: u64,
    align: u32,
    layers: u32,
    bpb: u32,
    tile_h: u32,
    tile_d: u32,
}
const _: () = assert!(size_of::<Desc>() == 40 && size_of::<Layout>() == 40);

type Device = Obj<dyn MTLDevice>;
type Buffer = Obj<dyn MTLBuffer>;
type Geometry = unsafe extern "C" fn(
    &Desc,
    u32,
    u32,
    &mut u32,
    &mut u32,
    &mut u32,
    &mut u64,
    &mut u32,
    &mut u32,
    &mut u32,
) -> i32;
type Swizzle = unsafe extern "C" fn(&Desc, u32, u32, *const u8, usize, *mut u8) -> i32;
type Deswizzle = unsafe extern "C" fn(&Desc, u32, u32, *const u8, *mut u8, usize) -> i32;
type Encode = unsafe extern "C" fn(
    &Obj<dyn MTLComputeCommandEncoder>,
    &Buffer,
    u64,
    &Desc,
    u32,
    u32,
    &Buffer,
    u64,
    usize,
) -> i32;
type Layers = unsafe extern "C" fn(
    &Obj<dyn MTL4ComputeCommandEncoder>,
    &Obj<dyn MTL4ArgumentTable>,
    &Buffer,
    usize,
    &Buffer,
    usize,
    u64,
    i32,
    &Desc,
    u32,
    u32,
    u32,
    &Buffer,
    u64,
    usize,
    usize,
) -> i32;
type Direct = unsafe extern "C" fn(
    &Obj<dyn MTL4ComputeCommandEncoder>,
    &Obj<dyn MTL4ArgumentTable>,
    &Buffer,
    usize,
    &Buffer,
    u64,
    &Desc,
    u32,
    &Obj<dyn MTLTexture>,
) -> i32;
type Single4 = unsafe extern "C" fn(
    &Obj<dyn MTL4ComputeCommandEncoder>,
    &Obj<dyn MTL4ArgumentTable>,
    &Buffer,
    usize,
    &Buffer,
    usize,
    u64,
    i32,
    &Desc,
    u32,
    u32,
    &Buffer,
    u64,
    usize,
) -> i32;

struct Cpu<'a> {
    layout: Symbol<'a, extern "C" fn(&Desc, &mut Layout)>,
    geom: Symbol<'a, Geometry>,
    swizzle: Symbol<'a, Swizzle>,
}
struct Gpu<'a> {
    decode: Symbol<'a, Deswizzle>,
    single: Symbol<'a, Encode>,
    layers: Symbol<'a, Layers>,
    single4: Symbol<'a, Single4>,
    direct: Symbol<'a, Direct>,
    supports: Symbol<'a, extern "C" fn(&Desc) -> i32>,
    sparse: bool,
}
impl<'a> Cpu<'a> {
    fn load(lib: &'a Library) -> Result<Self> {
        // SAFETY: Both builds implement nvn_tex.h and nvn_deswizzle.h.
        unsafe {
            Ok(Self {
                layout: lib.get(b"nvn_tex_layout")?,
                geom: lib.get(b"nvn_deswizzle_geom")?,
                swizzle: lib.get(b"nvn_swizzle")?,
            })
        }
    }
    fn geometry(&self, d: &Desc, level: u32) -> Result<(u32, u32, u32, u64, u32, u32, u32)> {
        let mut g = (0, 0, 0, 0, 0, 0, 0);
        // SAFETY: Every output is a distinct, initialized field.
        let rc = unsafe {
            (self.geom)(
                d, level, 0, &mut g.0, &mut g.1, &mut g.2, &mut g.3, &mut g.4, &mut g.5, &mut g.6,
            )
        };
        ensure!(rc == 0, "Invalid layout for level {level}");
        Ok(g)
    }
}
impl<'a> Gpu<'a> {
    fn init(lib: &'a Library, dev: &Device) -> Result<Self> {
        // SAFETY: nvn_deswizzle_gpu.h takes borrowed Objective-C objects.
        // The test retains dev, its resources and lib until all work finishes.
        unsafe {
            let init = lib.get::<unsafe extern "C" fn(&Device) -> i32>(b"nvn_deswz_gpu_init")?;
            ensure!(
                init(dev) == 0,
                "Could not initialize the installed Metal pipelines"
            );
            let sparse = lib.get::<extern "C" fn() -> i32>(b"nvn_deswz_gpu_sparse_supported")?;
            Ok(Self {
                decode: lib.get(b"nvn_deswizzle")?,
                single: lib.get(b"nvn_deswz_gpu_encode")?,
                layers: lib.get(b"nvn_deswz_gpu_encode_layers_m4")?,
                single4: lib.get(b"nvn_deswz_gpu_encode_m4")?,
                direct: lib.get(b"nvn_deswz_gpu_direct_m4")?,
                supports: lib.get(b"nvn_deswz_gpu_direct_supported")?,
                sparse: sparse() != 0,
            })
        }
    }
}

fn build(tree: &Path, dir: &Path) -> Result<(Library, Library)> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let host = tree.join("dm/host");
    let id = fs::read_to_string(tree.join(".feo-library"))?;
    let cpu = fs::read_to_string(tree.join(".feo-cpu"))?;
    ensure!(matches!(cpu.trim(), "apple-m1" | "apple-m4" | "native"));
    ensure!(id.trim().starts_with("feo-") && id.trim().ends_with(".a") && !id.contains('/'));
    let archive = host.join(id.trim());
    let reference = dir.join("cpu.dylib");
    let installed = dir.join("host.dylib");
    let options = ["-dynamiclib", "-O2", &format!("-mcpu={}", cpu.trim())];
    // Compile the external implementations themselves. Neither test driver
    // nor fixture generation depends on an Objective-C test translation unit.
    let status = Command::new("clang")
        .current_dir(repo.join("engine/dm/gfx"))
        .args(options)
        .args(["nvn/nvn_tex.c", "tex/nvn_deswizzle.c", "-o"])
        .arg(&reference)
        .status()?;
    ensure!(status.success(), "Pinned CPU reference failed to compile");
    // Limit the test dylib to GPU operations. Other archive members call
    // audio, save and lifecycle functions supplied only by the full host.
    let exports = [
        "nvn_deswizzle",
        "nvn_deswizzle_geom",
        "nvn_deswz_gpu_direct_m4",
        "nvn_deswz_gpu_direct_supported",
        "nvn_deswz_gpu_encode",
        "nvn_deswz_gpu_encode_layers_m4",
        "nvn_deswz_gpu_encode_m4",
        "nvn_deswz_gpu_init",
        "nvn_deswz_gpu_sparse_supported",
        "nvn_gpuarchiver_app_dir",
        "nvn_gpuarchiver_claim",
        "nvn_gpuarchiver_remove",
        "nvn_swizzle",
        "nvn_tex_layout",
    ];
    let status = Command::new("clang")
        .args(options)
        .arg(archive)
        .args(exports.map(|name| format!("-Wl,-u,_{name},-exported_symbol,_{name}")))
        .args([
            "-lobjc",
            "-framework",
            "Metal",
            "-framework",
            "Foundation",
            "-Wl,-dead_strip",
            "-o",
        ])
        .arg(&installed)
        .status()?;
    ensure!(status.success(), "Could not link installed Metal host");
    // SAFETY: Both libraries were linked above into this private directory.
    unsafe { Ok((Library::new(reference)?, Library::new(installed)?)) }
}

fn upload(dev: &Device, bytes: &[u8]) -> Result<Retained<Buffer>> {
    let ptr = NonNull::from(bytes.first().context("Empty upload")?).cast();
    // SAFETY: Metal copies this entire slice synchronously.
    unsafe {
        dev.newBufferWithBytes_length_options(
            ptr,
            bytes.len(),
            MTLResourceOptions::StorageModeShared,
        )
    }
    .context("Metal upload failed")
}
fn destination(dev: &Device, n: usize, value: u8) -> Result<Retained<Buffer>> {
    let b = dev
        .newBufferWithLength_options(n, MTLResourceOptions::StorageModeShared)
        .context("Metal allocation failed")?;
    // SAFETY: The buffer is fresh, shared and not yet visible to the GPU.
    unsafe { b.contents().cast::<u8>().as_ptr().write_bytes(value, n) };
    Ok(b)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Single,
    Odd,
    Batch,
    Perf,
    Negative,
}

struct Record {
    level: u32,
    layer: u32,
    offset: usize,
    pitch: usize,
    rows: usize,
    width: usize,
}
struct Input {
    desc: Desc,
    src_off: usize,
    source: Vec<u8>,
    expected: Vec<u8>,
    records: Vec<Record>,
    layers: u32,
}

impl Input {
    fn make(cpu: &[Cpu; 2], d: Desc, mode: Mode) -> Result<Self> {
        let [a, b] = cpu.each_ref().map(|api| {
            let mut layout = Layout::default();
            (api.layout)(&d, &mut layout);
            layout
        });
        ensure!(
            a == b && a.size > 0 && a.layers > 0,
            "Layout mismatch: {a:?} vs {b:?}"
        );
        let src_off = if mode == Mode::Odd { 4 } else { 0 };
        let mut source = vec![0; src_off + a.size as usize + 32];
        let mut oracle = source.clone();
        let single = matches!(mode, Mode::Single | Mode::Odd);
        let mut expected = vec![0; if single { 4 } else { 0 }];
        let mut records = Vec::new();
        let levels = if mode == Mode::Negative { 1 } else { d.levels };
        for level in 0..levels {
            let g = cpu[0].geometry(&d, level)?;
            ensure!(
                cpu[1].geometry(&d, level)? == g,
                "Geometry mismatch L{level}"
            );
            let width = g.0 as usize;
            let rows = g.1 as usize * g.2 as usize;
            for layer in 0..a.layers {
                let i = records.len();
                let pitch = match mode {
                    Mode::Odd if i == 0 => width + 3,
                    Mode::Batch => width.next_multiple_of(4),
                    _ => width,
                };
                let offset = expected.len().next_multiple_of(4);
                let end = offset + rows * pitch;
                expected.resize(end + if single { 7 } else { 0 }, 0);
                let seed = match mode {
                    Mode::Batch => 101 + level * 31 + layer * 13 + u32::from(d.gob_order) * 7,
                    Mode::Perf => 7 + level,
                    Mode::Negative => 91,
                    _ => 17 + i as u32 * 29,
                };
                for (n, v) in expected[offset..end].iter_mut().enumerate() {
                    *v = (seed as usize + n * 37 + (n >> 7)) as u8;
                }
                for (api, bytes) in [(&cpu[0], &mut oracle), (&cpu[1], &mut source)] {
                    // SAFETY: The two implementations agreed on the complete
                    // layout, row size, slices and layers before allocation.
                    let rc = unsafe {
                        (api.swizzle)(
                            &d,
                            level,
                            layer,
                            expected[offset..end].as_ptr(),
                            pitch,
                            bytes[src_off..].as_mut_ptr(),
                        )
                    };
                    ensure!(rc == 0, "Swizzle failed L{level} layer {layer}");
                }
                records.push(Record {
                    level,
                    layer,
                    offset,
                    pitch,
                    rows,
                    width,
                });
            }
        }
        ensure!(
            source == oracle,
            "CPU swizzle differs from the pinned reference"
        );
        Ok(Self {
            desc: d,
            src_off,
            source,
            expected,
            records,
            layers: a.layers,
        })
    }

    // SAFETY: Call only after completion of all GPU writes to this buffer.
    unsafe fn verify(&self, dst: &Buffer, sentinel: u8, negative: bool) -> Result<()> {
        let out =
            unsafe { slice::from_raw_parts(dst.contents().cast::<u8>().as_ptr(), dst.length()) };
        ensure!(
            out[self.expected.len()..].iter().all(|&b| b == sentinel),
            "Metal wrote past the output"
        );
        if negative {
            ensure!(
                out[..self.expected.len()] != self.expected,
                "Wrong mip level went undetected"
            );
            return Ok(());
        }
        for r in &self.records {
            for y in 0..r.rows {
                let offset = r.offset + y * r.pitch;
                let row = offset..offset + r.width;
                ensure!(
                    out[row.clone()] == self.expected[row],
                    "Mismatch L{} layer {} row {y}",
                    r.level,
                    r.layer
                );
            }
        }
        Ok(())
    }

    fn run(&self, dev: &Device, q: &Obj<dyn MTLCommandQueue>, gpu: &Gpu, mode: Mode) -> Result<()> {
        if mode == Mode::Perf {
            let mut actual = vec![0; self.expected.len()];
            let now = Instant::now();
            for r in &self.records {
                // SAFETY: Contiguous output follows the validated level spans.
                let rc = unsafe {
                    (gpu.decode)(
                        &self.desc,
                        r.level,
                        r.layer,
                        self.source.as_ptr(),
                        actual[r.offset..].as_mut_ptr(),
                        r.pitch,
                    )
                };
                ensure!(rc == 0);
            }
            let cpu = now.elapsed();
            ensure!(actual == self.expected, "CPU mip-chain mismatch");
            print!(
                "2048x2048 RGBA8 mip chain ({} bytes): CPU {cpu:.3?}",
                actual.len()
            );
        }
        let src = upload(dev, &self.source)?;
        let dst = destination(dev, self.expected.len() + 64, 0xcd)?;
        let start = Instant::now();
        let cb = q.commandBuffer().context("Missing Metal command buffer")?;
        let enc = cb
            .computeCommandEncoder()
            .context("Missing compute encoder")?;
        for r in &self.records {
            let level = if mode == Mode::Negative { 1 } else { r.level };
            // SAFETY: Retained resources remain alive through waitUntilCompleted.
            // The negative control encodes a smaller valid mip into a larger row.
            let rc = unsafe {
                (gpu.single)(
                    &enc,
                    &src,
                    self.src_off as u64,
                    &self.desc,
                    level,
                    r.layer,
                    &dst,
                    r.offset as u64,
                    r.pitch,
                )
            };
            ensure!(rc == 0, "Encode failed L{level} layer {}", r.layer);
        }
        enc.endEncoding();
        let encoded = start.elapsed();
        cb.commit();
        cb.waitUntilCompleted();
        if mode == Mode::Perf {
            println!(", GPU encode {encoded:.3?}, total {:.3?}", start.elapsed());
        }
        ensure!(
            cb.status() == MTLCommandBufferStatus::Completed,
            "GPU command error: {:?}",
            cb.error()
        );
        // SAFETY: Completion above synchronizes all writes.
        unsafe { self.verify(&dst, 0xcd, mode == Mode::Negative) }
    }
}

// Reverse physical pages while keeping the sparse table in logical order.
// Return the backing allocation too so it remains resident until completion.
fn pages(dev: &Device, bytes: &[u8]) -> Result<(Retained<Buffer>, Retained<Buffer>)> {
    let size = bytes.len().next_multiple_of(4096);
    let mut reversed = vec![0; size];
    for (src, dst) in bytes.chunks(4096).zip(reversed.rchunks_mut(4096)) {
        dst[..src.len()].copy_from_slice(src);
    }
    let backing = upload(dev, &reversed)?;
    let base = backing.gpuAddress();
    let table: Vec<_> = (0..size / 4096)
        .rev()
        .flat_map(|i| (base + (i * 4096) as u64).to_le_bytes())
        .collect();
    Ok((upload(dev, &table)?, backing))
}

fn metal4(cpu: &[Cpu; 2], dev: &Device, gpu: &Gpu) -> Result<()> {
    let queue = dev.newMTL4CommandQueue().context("Missing Metal 4 queue")?;
    let allocator = dev
        .newCommandAllocator()
        .context("Missing Metal 4 allocator")?;
    let cb = dev
        .newCommandBuffer()
        .context("Missing Metal 4 command buffer")?;
    let ad = MTL4ArgumentTableDescriptor::new();
    ad.setMaxBufferBindCount(8);
    ad.setMaxTextureBindCount(1);
    let table = dev
        .newArgumentTableWithDescriptor_error(&ad)
        .map_err(|e| anyhow::anyhow!("Argument table: {e}"))?;
    let event = dev.newSharedEvent().context("Missing shared event")?;
    let params = destination(dev, 65536, 0)?;
    let rd = MTLResidencySetDescriptor::new();
    // SAFETY: Sixteen entries exceed the four concurrent allocations used here.
    unsafe {
        rd.setInitialCapacity(16);
    }
    let set = dev
        .newResidencySetWithDescriptor_error(&rd)
        .map_err(|e| anyhow::anyhow!("Residency set: {e}"))?;
    queue.addResidencySet(&set);
    let mut submitted = 0u64;
    let mut cases = vec![];
    for gob_order in 0..2 {
        for d in [
            texture(4, RGBA8, 17, 9, 5, 2),
            texture(8, BC7, 30, 18, 1, 3),
            texture(4, R8, 19, 11, 4, 2),
        ] {
            cases.push(Desc { gob_order, ..d });
        }
    }
    for i in 0..200u32 {
        let cube = i % 3 == 0;
        let fmt = [R8, RGBA8, BC7, DXT1, RGBA16F][i as usize % 5];
        let mut d = texture(
            if cube { 8 } else { 4 },
            fmt,
            17 + i * 11 % 89,
            9 + i * 23 % 109,
            if cube { 1 } else { 2 + i % 6 },
            1 + i % 4,
        );
        d.gob_order = (i % 2) as u16;
        cases.push(d);
    }
    for d in cases {
        let input = Input::make(cpu, d, Mode::Batch)?;
        for (sparse, per_layer) in [(false, false), (true, false), (false, true), (true, true)] {
            if sparse && !gpu.sparse {
                continue;
            }
            autoreleasepool(|_| -> Result<()> {
                let (src, backing) = if sparse {
                    let (src, backing) = pages(dev, &input.source)?;
                    (src, Some(backing))
                } else {
                    (upload(dev, &input.source)?, None)
                };
                let dst = destination(dev, input.expected.len() + 64, 0xcc)?;
                for b in [&params, &src, &dst].into_iter().chain(backing.iter()) {
                    set.addAllocation(Obj::from_ref(&**b));
                }
                set.commit();
                allocator.reset();
                cb.beginCommandBufferWithAllocator(&allocator);
                let enc = cb
                    .computeCommandEncoder()
                    .context("Missing Metal 4 encoder")?;
                for r in input.records.iter().filter(|r| per_layer || r.layer == 0) {
                    if per_layer {
                        // SAFETY: one distinct 128-byte parameter slot per layer.
                        let rc = unsafe {
                            (gpu.single4)(
                                &enc,
                                &table,
                                &params,
                                128 * (r.level * input.layers + r.layer) as usize,
                                &src,
                                0,
                                0,
                                i32::from(sparse),
                                &d,
                                r.level,
                                r.layer,
                                &dst,
                                r.offset as u64,
                                r.pitch,
                            )
                        };
                        ensure!(rc == 0, "Single Metal 4 encode failed");
                        continue;
                    }
                    // SAFETY: One padded record per level in params, a single
                    // contiguous destination image per layer, all buffers resident.
                    let rc = unsafe {
                        (gpu.layers)(
                            &enc,
                            &table,
                            &params,
                            128 * r.level as usize,
                            &src,
                            0,
                            0,
                            i32::from(sparse),
                            &d,
                            r.level,
                            0,
                            input.layers,
                            &dst,
                            r.offset as u64,
                            r.pitch,
                            r.pitch * r.rows,
                        )
                    };
                    ensure!(rc == 0, "Metal 4 encode failed for level {}", r.level);
                }
                enc.endEncoding();
                cb.endCommandBuffer();
                let mut command = NonNull::from(&*cb);
                // SAFETY: One completed command recording, retained until the event.
                unsafe {
                    queue.commit_count(NonNull::from(&mut command), 1);
                }
                submitted += 1;
                queue.signalEvent_value(Obj::from_ref(&*event), submitted);
                ensure!(
                    event.waitUntilSignaledValue_timeoutMS(submitted, 10000),
                    "Metal 4 command timed out"
                );
                // SAFETY: The queue has signaled completion above.
                unsafe {
                    input.verify(&dst, 0xcc, false)?;
                }
                set.removeAllAllocations();
                set.commit();
                Ok(())
            })
            .with_context(|| format!("Metal 4 sparse={sparse}, {d:?}"))?;
        }
    }
    println!(
        "Metal 4: {submitted} batched and per-layer round trips passed (sparse supported: {})",
        gpu.sparse
    );
    // Raw RGBA16F bits via an integer array view, across all layers and mips.
    for i in 0..200u32 {
        autoreleasepool(|_| -> Result<()> {
            let mut d = texture(
                4,
                RGBA16F,
                5 + i * 11 % 60,
                4 + i * 7 % 47,
                32 + i % 3,
                1 + i % 3,
            );
            d.gob_order = (i % 2) as u16;
            ensure!((gpu.supports)(&d) == 1 && (gpu.supports)(&Desc { width: 65, ..d }) == 0);
            let input = Input::make(cpu, d, Mode::Batch)?;
            let src = upload(dev, &input.source)?;
            let desc = MTLTextureDescriptor::new();
            desc.setTextureType(MTLTextureType::Type2DArray);
            desc.setPixelFormat(MTLPixelFormat::RGBA16Uint);
            desc.setUsage(MTLTextureUsage::ShaderWrite);
            desc.setStorageMode(MTLStorageMode::Shared);
            // SAFETY: bounded 2D array dimensions with at most three mip levels.
            unsafe {
                desc.setWidth(d.width as usize);
                desc.setHeight(d.height as usize);
                desc.setArrayLength(input.layers as usize);
                desc.setMipmapLevelCount(d.levels as usize);
            }
            let view = dev
                .newTextureWithDescriptor(&desc)
                .context("Missing integer texture")?;
            set.addAllocation(Obj::from_ref(&*src));
            set.addAllocation(Obj::from_ref(&*params));
            set.addAllocation(Obj::from_ref(&*view));
            set.commit();
            allocator.reset();
            cb.beginCommandBufferWithAllocator(&allocator);
            let enc = cb
                .computeCommandEncoder()
                .context("Missing Metal 4 encoder")?;
            // SAFETY: test invalid offsets first, then distinct padded records.
            unsafe {
                ensure!(
                    (gpu.direct)(&enc, &table, &params, usize::MAX, &src, 0, &d, 0, &view) == -1
                );
                ensure!((gpu.direct)(&enc, &table, &params, 0, &src, 1, &d, 0, &view) == -1);
                for level in 0..d.levels {
                    ensure!(
                        (gpu.direct)(
                            &enc,
                            &table,
                            &params,
                            128 * level as usize,
                            &src,
                            0,
                            &d,
                            level,
                            &view
                        ) == 0
                    );
                }
            }
            enc.endEncoding();
            cb.endCommandBuffer();
            let mut command = NonNull::from(&*cb);
            unsafe {
                queue.commit_count(NonNull::from(&mut command), 1);
            }
            submitted += 1;
            queue.signalEvent_value(Obj::from_ref(&*event), submitted);
            ensure!(
                event.waitUntilSignaledValue_timeoutMS(submitted, 10000),
                "Direct dispatch timed out"
            );
            let mut actual = vec![0u8; input.expected.len()];
            for r in &input.records {
                let region = MTLRegion {
                    origin: MTLOrigin { x: 0, y: 0, z: 0 },
                    size: MTLSize {
                        width: r.width / 8,
                        height: r.rows,
                        depth: 1,
                    },
                };
                // SAFETY: GPU completion above, exact CPU layout and live output storage.
                unsafe {
                    view.getBytes_bytesPerRow_bytesPerImage_fromRegion_mipmapLevel_slice(
                        NonNull::from(&mut actual[r.offset]).cast(),
                        r.pitch,
                        r.pitch * r.rows,
                        region,
                        r.level as usize,
                        r.layer as usize,
                    )
                };
            }
            ensure!(actual == input.expected, "Direct Metal mismatch {d:?}");
            set.removeAllAllocations();
            set.commit();
            Ok(())
        })?;
    }
    println!("Metal 4: 200 direct integer array readbacks passed");
    Ok(())
}

fn cases() -> Vec<Desc> {
    vec![
        texture(1, RGBA8, 1, 1, 1, 1),
        texture(1, RGBA8, 3, 5, 1, 1),
        texture(1, RGBA8, 64, 64, 1, 1),
        texture(1, RGBA8, 1000, 700, 1, 1),
        texture(1, RGBA8, 2048, 2048, 1, 12),
        texture(1, R8, 3, 1, 1, 1),
        texture(1, R8, 17, 1, 1, 1),
        texture(1, RGBA16F, 17, 9, 1, 2),
        texture(1, RGBA32F, 17, 9, 1, 2),
        texture(1, DXT1, 30, 18, 1, 4),
        texture(1, DXT3, 30, 18, 1, 4),
        texture(1, BC7, 30, 18, 1, 4),
        texture(4, RGBA8, 17, 9, 5, 2),
        texture(8, RGBA8, 17, 9, 1, 2),
        texture(2, RGBA8, 64, 64, 16, 7),
        Desc {
            pkg_layout: 1,
            ..texture(2, RGBA8, 32, 32, 32, 6)
        },
        Desc {
            pkg_layout: 0x13,
            ..texture(2, RGBA8, 32, 32, 32, 6)
        },
        Desc {
            flags: 0x200,
            ..texture(1, RGB5A1, 320, 320, 1, 1)
        },
        Desc {
            flags: 0x200,
            ..texture(4, RGBA8, 64, 64, 3, 7)
        },
    ]
}

#[test]
#[ignore = "requires the installed host, pinned engine and Metal 4"]
fn metal() -> Result<()> {
    let tree = env::var_os("FEO_HOST_TREE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("HOME").unwrap())
                .join("Library/Application Support/NX2AppleRust/runtime")
        })
        .canonicalize()?;
    let tmp = tempfile::tempdir()?;
    let (reference, installed) = build(&tree, tmp.path())?;
    let cpu = [Cpu::load(&reference)?, Cpu::load(&installed)?];
    ensure!(
        *cpu[0].swizzle as usize != *cpu[1].swizzle as usize,
        "Duplicate CPU symbols"
    );
    autoreleasepool(|_| -> Result<()> {
        let dev = MTLCreateSystemDefaultDevice().context("Missing Metal device")?;
        archive(&installed)?;
        let gpu = Gpu::init(&installed, &dev)?;
        let q = dev.newCommandQueue().context("Missing Metal queue")?;
        let run = |d, mode| {
            autoreleasepool(|_| Input::make(&cpu, d, mode)?.run(&dev, &q, &gpu, mode))
                .with_context(|| format!("GPU case {d:?}"))
        };
        for gob_order in 0..2 {
            for (i, mut d) in cases().into_iter().enumerate() {
                d.gob_order = gob_order;
                run(
                    d,
                    if gob_order == 0 && i == 1 {
                        Mode::Odd
                    } else {
                        Mode::Single
                    },
                )?;
            }
        }
        run(texture(1, RGBA8, 64, 64, 1, 2), Mode::Negative)?;
        run(texture(1, RGBA8, 2048, 2048, 1, 12), Mode::Perf)?;
        for i in 0..200u32 {
            let f = [RGBA8, R8, RGBA16F, DXT1, BC7][i as usize % 5];
            let mut d = texture(
                4,
                f,
                33 + i * 43 % 615,
                23 + i * 59 % 307,
                1 + i % 3,
                1 + i % 4,
            );
            d.gob_order = (i % 2) as u16;
            run(d, if i % 7 == 0 { Mode::Odd } else { Mode::Single })?;
        }
        println!(
            "{}: 38 pinned cases and 200 generated round trips passed. Wrong mip detected.",
            dev.name()
        );
        metal4(&cpu, &dev, &gpu)
    })
}

// Exercise cache claims in private synthetic directories only. A bundled
// process may own its own compiler state, a bare test process never does.
fn archive(lib: &Library) -> Result<()> {
    use objc2::{class, msg_send, runtime::AnyObject};
    use std::{
        ffi::CString,
        os::{
            fd::FromRawFd,
            unix::{ffi::OsStrExt, fs::symlink},
        },
    };
    type Id = *mut AnyObject;
    type Claim = unsafe extern "C" fn(Id, *mut i32) -> Id;
    type Remove = unsafe extern "C" fn(Id, Id) -> i32;
    // SAFETY: the symbols follow nvn_gpuarchiver.h. The autorelease pool
    // retains every snapshot until the corresponding checks have completed.
    unsafe {
        let app_dir = lib.get::<unsafe extern "C" fn() -> Id>(b"nvn_gpuarchiver_app_dir")?;
        let claim = lib.get::<Claim>(b"nvn_gpuarchiver_claim")?;
        let remove = lib.get::<Remove>(b"nvn_gpuarchiver_remove")?;
        ensure!(
            app_dir().is_null(),
            "Bare process claimed a Metal compiler directory"
        );
        for i in 0..200 {
            autoreleasepool(|_| -> Result<()> {
                let tmp = tempfile::tempdir()?;
                let dir = tmp.path().join("com.apple.gpuarchiver");
                let stale = dir.join(format!("gpuarchiver-old-{i}"));
                let swapped = dir.join("gpuarchiver-replaced");
                let keep = dir.join("foreign");
                let late = dir.join("gpuarchiver-live");
                fs::create_dir_all(stale.join("nested"))?;
                fs::create_dir_all(&swapped)?;
                fs::create_dir_all(&keep)?;
                fs::write(keep.join("keep"), b"keep")?;
                fs::write(stale.join("nested/pipeline"), b"expired")?;
                symlink(&keep, stale.join("nested/link"))?;
                symlink(&keep, dir.join("gpuarchiver-link"))?;
                fs::write(dir.join("gpuarchiver-file"), b"file")?;
                let path = CString::new(dir.as_os_str().as_bytes())?;
                let name: Retained<AnyObject> =
                    msg_send![class!(NSString),stringWithUTF8String:path.as_ptr()];
                let dir_obj = Retained::as_ptr(&name).cast_mut();
                let acquire = || -> Result<(Id, fs::File)> {
                    let mut fd = -1;
                    let result = claim(dir_obj, &mut fd);
                    ensure!(fd >= 0);
                    Ok((result, fs::File::from_raw_fd(fd)))
                };
                let (snapshot, first) = acquire()?;
                ensure!(!snapshot.is_null());
                let count: usize = msg_send![snapshot, count];
                ensure!(count == 2);
                fs::create_dir(&late)?;
                let (other, second) = acquire()?;
                ensure!(other.is_null());
                drop(first);
                let (other, third) = acquire()?;
                ensure!(other.is_null());
                drop((second, third));
                let (again, last) = acquire()?;
                ensure!(!again.is_null());
                let count: usize = msg_send![again, count];
                ensure!(count == 3);
                fs::rename(&swapped, tmp.path().join("moved"))?;
                match i % 3 {
                    0 => fs::create_dir(&swapped)?,
                    1 => symlink(&keep, &swapped)?,
                    _ => fs::write(&swapped, b"new")?,
                }
                ensure!(remove(dir_obj, snapshot) == 1 && remove(dir_obj, snapshot) == 0);
                ensure!(!stale.exists() && late.is_dir() && swapped.exists());
                ensure!(dir.join("gpuarchiver-link").is_symlink());
                ensure!(fs::read(dir.join("gpuarchiver-file"))? == b"file");
                ensure!(fs::read(keep.join("keep"))? == b"keep");
                drop(last);
                fs::remove_file(tmp.path().join("gpuarchiver.lock"))?;
                symlink(keep.join("keep"), tmp.path().join("gpuarchiver.lock"))?;
                let mut fd = 0;
                ensure!(claim(dir_obj, &mut fd).is_null() && fd == -1);
                Ok(())
            })?;
        }
    }
    println!("200 compiler cache locking, identity and symlink trials passed");
    Ok(())
}
