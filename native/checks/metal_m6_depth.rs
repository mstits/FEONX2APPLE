// Compare pin and Rust replay decisions under the same synthetic writes,
// registrations, shader cache hits and invalidations.
use super::*;
use core::mem::zeroed;
use core::slice;

unsafe extern "C" {
    fn pin_cache() -> *mut [Cache; 8];
    fn pin_write(pass: *const Pass, sc: Scissor, vp: *const [f32; 4], full: i32);
    fn pin_index(reg: *mut Registration, n: i32, generation: u64, count: *mut i32) -> *const i32;
    fn pin_fast(x: *const u32, out: *mut u32);
    fn free(p: Id);
}

#[unsafe(export_name = "dm_log")]
extern "C" fn fatal(_format: *const c_char) {
    std::process::abort()
}

static STENCIL: AtomicI32 = AtomicI32::new(0);
#[unsafe(export_name = "feo_fb_stencil")]
extern "C" fn stencil() -> i32 {
    STENCIL.load(Ordering::Relaxed)
}

#[unsafe(export_name = "feo_fb_pool_gen")]
extern "C" fn pool_gen() -> u64 {
    45
}

#[unsafe(export_name = "feo_fb_reg")]
unsafe extern "C" fn reg(g: u64, id: *mut i32, sampler: *mut i32) -> i32 {
    unsafe {
        *id = ((g * 127) % 8247) as i32 - 6;
        *sampler = i32::from(g.is_multiple_of(7));
        i32::from(!g.is_multiple_of(113))
    }
}

struct Rng(u64);
impl Rng {
    fn word(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as u32
    }
}
fn handle(n: usize) -> Id {
    ptr::without_provenance_mut(n)
}

fn bounds(rng: &mut Rng) {
    unsafe {
        let reference = pin_cache();
        let mut pass: Pass = zeroed();
        let mut collapsed = false;
        for round in 0..512 {
            pass.source = handle(9);
            pass.heap = handle(if round % 4 == 0 { 0 } else { 8 });
            pass.width = 1024 + (rng.word() % 1024) as usize;
            pass.height = 2048 + (rng.word() % 64) as usize;
            pass.level = round % 6;
            pass.layer = round % 8;
            let mut actual: [Cache; 8] = zeroed();
            for (i, e) in actual.iter_mut().enumerate() {
                e.source = if i < 5 { pass.source } else { handle(i) };
                e.heap = if i == 7 { handle(8) } else { handle(i) };
                e.incremental = i32::from(i != 3);
                e.level = pass.level + i32::from(i == 2);
                e.layer = pass.layer + i32::from(i == 4);
                e.full = i32::from(i == 1);
            }
            ptr::copy_nonoverlapping(&raw const actual, reference, 1);
            for draw in 0..96 {
                let sc = Scissor {
                    x: (rng.word() % 2048) as usize,
                    y: (rng.word() % 2060) as usize,
                    width: (rng.word() % 96) as usize,
                    height: (rng.word() % 128) as usize,
                };
                let mut vp = [
                    sc.x as f32 + 0.25,
                    sc.y as f32 - 3.5,
                    (rng.word() % 400) as f32 - 200.0,
                    (rng.word() % 400) as f32 - 200.0,
                ];
                if draw == 94 {
                    vp[0] = match round % 4 {
                        0 => f32::NAN,
                        1 => f32::INFINITY,
                        2 => -1.01e7,
                        _ => vp[0],
                    };
                }
                let viewport = (draw % 3 != 0).then_some(vp);
                let full = draw == 95;
                pin_write(
                    &pass,
                    sc,
                    viewport.as_ref().map_or(null(), ptr::from_ref),
                    i32::from(full),
                );
                let old = actual[0].count;
                if let Some(b) = if full { None } else { clip(sc, viewport) } {
                    if let Some(r) = Rect::bounded(b, pass.width, pass.height) {
                        record(
                            &mut actual,
                            pass.source,
                            pass.heap,
                            Some((pass.level, pass.layer, r)),
                        );
                    }
                } else {
                    record(&mut actual, pass.source, pass.heap, None);
                }
                collapsed |= old == 16 && actual[0].count == 1;
                for (a, b) in actual.iter().zip(&*reference) {
                    assert_eq!(
                        (a.count, a.full),
                        (b.count, b.full),
                        "round {round}, draw {draw}"
                    );
                    assert_eq!(a.rects, b.rects, "round {round}, draw {draw}");
                    for i in 0..a.count as usize {
                        assert!(a.rects[..i].iter().all(|q| !q.overlaps(a.rects[i])));
                    }
                }
            }
        }
        assert!(collapsed);
    }
}

fn registry(rng: &mut Rng) {
    unsafe {
        let mut values: Vec<Registration> = (0..8239).map(|_| zeroed()).collect();
        let table = values.as_ptr();
        let n = values.len() as i32;
        let mut ids = null_mut();
        let mut membership = null_mut();
        let (mut size, mut count, mut capacity, mut generation) = (0, 0, 0, 0);
        let now = AtomicU64::new(1);
        let env = Feedback {
            registry: &table,
            registered: &n,
            ids: &mut ids,
            membership: &mut membership,
            size: &mut size,
            count: &mut count,
            capacity: &mut capacity,
            generation: &mut generation,
            reg: &now,
            ..zeroed()
        };
        let fill = |r: &mut Registration, x: u32| {
            r.ok = i32::from(x & 3 != 0);
            r.gone = i32::from(x & 16 != 0);
            r.texture.format = 0x30 + ((x >> 6) & 31) as i32;
            r.has_view = i32::from(x & 8 != 0);
            r.descriptor.flags = x as u8;
            r.descriptor.format = 0x30 + ((x >> 12) & 15) as u16;
        };
        for r in &mut values {
            fill(r, rng.word());
        }
        for i in 0..1024 {
            let steps = match i % 64 {
                0 => 32768,
                1 => 0,
                _ => 1 + (rng.word() % 32) as u64,
            };
            let old = now.fetch_add(steps, Ordering::SeqCst);
            for g in old + 1..=old + steps.min(200) {
                let (mut id, mut sampler) = (0, 0);
                reg(g, &mut id, &mut sampler);
                if let Some(r) = values.get_mut(id as usize) {
                    fill(r, rng.word());
                }
            }
            let mut found = 0;
            let expected = pin_index(values.as_mut_ptr(), n, old + steps, &mut found);
            env.depth_ids();
            assert_eq!(count, found, "generation {}", old + steps);
            assert_eq!(generation, old + steps);
            assert_eq!(
                slice::from_raw_parts(ids, count as usize),
                slice::from_raw_parts(expected, count as usize)
            );
        }
        free(ids.cast());
        free(membership.cast());
    }
}

fn fast(rng: &mut Rng) {
    unsafe {
        for i in 0..4096 {
            let x = [
                rng.word() & 0x01ff_ffff & if i % 3 == 0 { 0xffff_0000 } else { u32::MAX },
                rng.word(),
                rng.word() & 255,
                rng.word() & 7,
                rng.word() & 255,
                rng.word() & 3,
                if i % 2 == 0 { 0 } else { rng.word() },
                rng.word() % 22,
            ];
            STENCIL.store(i32::from(x[3] & 4 != 0 && i % 7 != 0), Ordering::Relaxed);
            let mut expected = [0; 6];
            pin_fast(x.as_ptr(), expected.as_mut_ptr());
            let pass = Pass {
                serial: 1,
                ..zeroed()
            };
            let encoder = handle(8);
            let mut seq = 85;
            let mut n = 3;
            let mut written = x[4];
            let mut dwrote = x[5];
            let slots: [u64; 16] =
                core::array::from_fn(|j| if x[6] >> j & 1 != 0 { 35 } else { 31 });
            let mut rc = FastCache {
                pass: 1,
                targets: 17,
                arguments: 24,
                bindings: 97,
                ordinal: 49,
                gens: Generations {
                    uniform: 34,
                    reads: 59,
                    deferred: 67,
                    pool: 45,
                    pending: 7,
                    base: 31,
                },
            };
            let fgen = AtomicU64::new(97);
            let (setrt, mut rebind, mut pool_seq, over, storage_over, pending, base, ubdv) = (
                17 + u64::from(x[7] == 5),
                i32::from(x[7] == 1),
                if x[7] == 2 { 85 } else { 0 },
                i32::from(x[7] == 3),
                i32::from(x[7] == 4),
                7 + i32::from(x[7] == 6),
                31 + i32::from(x[7] == 7),
                67 + u64::from(x[7] == 8),
            );
            let mut read = 0;
            let mut dread = 0;
            let env = Feedback {
                pass: &pass,
                encoder: &encoder,
                draw: &mut seq,
                n: &mut n,
                written: &mut written,
                dwrote: &mut dwrote,
                slots: slots.as_ptr(),
                agen: &24,
                stat_pass: &49,
                pass_num: &49,
                ugen: &43,
                rcg: &59,
                fgen: &fgen,
                setrt: &setrt,
                rebind: &mut rebind,
                pool_seq: &mut pool_seq,
                over: &over,
                storage_over: &storage_over,
                pending: &pending,
                base: &base,
                ubdv: &ubdv,
                read: &mut read,
                dread: &mut dread,
                ..zeroed()
            };
            let draw = Draw {
                program: handle(2),
                fs: handle(3),
                discard: x[3] & 1 != 0,
                depth: x[3] & 2 != 0,
                stencil: x[3] & 4 != 0,
                channels: x[1],
            };
            let hit = draw.fast(&env, &mut rc, x[0], x[2]);
            assert_eq!(
                [
                    u32::from(hit),
                    seq as u32,
                    n as u32,
                    written,
                    dwrote,
                    rc.gens.uniform as u32
                ],
                expected,
                "case {i}"
            );
        }
    }
}

fn mipmaps() {
    for levels in 1..=16 {
        for target in 0..levels {
            for lo in 0..levels {
                for hi in lo..levels {
                    let upper = (hi + 1).min(levels - 1);
                    let plan = sampling(levels, target, Some((lo, hi, upper)));
                    match plan {
                        Sampling::Pinned(x) => assert!(lo == hi && x as i32 == lo && lo != target),
                        Sampling::Below(n) => assert!(lo < target && n as i32 == target),
                        Sampling::Above => assert!(lo > target && hi > lo),
                        Sampling::Snapshot(a, b) => assert_eq!((a, b), (target, upper)),
                    }
                }
            }
        }
    }
    let large = Rect {
        x: 0,
        y: 0,
        right: 75,
        bottom: 100,
    };
    let thin = Rect {
        x: 80,
        y: 0,
        right: 90,
        bottom: 100,
    };
    assert_eq!(copies(Some(&[large]), 10000), Copies::Partial(7500));
    assert_eq!(copies(Some(&[large, thin]), 10000), Copies::Whole);
    assert_eq!(copies(Some(&[]), 10000), Copies::Skip);
    assert_eq!(copies(None, 10000), Copies::Whole);
}

pub fn run() {
    let mut rng = Rng(0x913d_2473_b891_8134);
    bounds(&mut rng);
    registry(&mut rng);
    fast(&mut rng);
    mipmaps();
    encode(&mut rng);
    descriptors(&mut rng);
    println!(
        "Metal feedback matched 49,152 bounded writes, 1,024 registration updates and 4,096 draw-cache decisions from the pin. Mip selection, 512 copy sequences and 512 Metal descriptor cases passed."
    );
}

use core::cell::RefCell;

#[derive(PartialEq, Eq, Debug)]
enum Event {
    Land,
    Flush,
    Blit,
    Copy(usize, usize, usize, usize),
    Sync,
}

thread_local! {
    static EVENTS:RefCell<Vec<Event>>=const {RefCell::new(Vec::new())};
}
fn note(event: Event) {
    EVENTS.with_borrow_mut(|v| v.push(event));
}

#[unsafe(export_name = "feo_fb_clear")]
extern "C" fn clear(_: *const Texture, land: i32) -> i32 {
    assert_eq!(land, 1);
    note(Event::Land);
    1
}
#[unsafe(export_name = "feo_fb_flush")]
extern "C" fn flush(end: i32) {
    assert_eq!(end, 0);
    note(Event::Flush);
}
#[unsafe(export_name = "feo_fb_blit")]
extern "C" fn blit() -> Id {
    note(Event::Blit);
    handle(5)
}
#[unsafe(export_name = "feo_fb_copy")]
extern "C" fn copy_command(
    encoder: Id,
    source: Id,
    snap: Id,
    sl: usize,
    lv: usize,
    ds: usize,
    dl: usize,
    Triple(x, y, z): Triple,
    Triple(w, h, d): Triple,
) {
    assert_eq!((encoder, source, snap), (handle(5), null_mut(), handle(6)));
    assert_eq!((sl, lv, ds, dl, z, d), (3, 2, 0, 0, 0, 1));
    note(Event::Copy(x, y, w, h));
}
#[unsafe(export_name = "feo_fb_sync")]
extern "C" fn sync_pass() {
    note(Event::Sync);
}
#[unsafe(export_name = "nvn_sparse_gen")]
extern "C" fn sparse_gen() -> u64 {
    99
}

fn encode(rng: &mut Rng) {
    unsafe {
        let targets: Targets = zeroed();
        for trial in 0..512 {
            let format = [250, 252, 260, 253][trial % 4];
            let bpp = [2, 4, 5, 4][trial % 4];
            let w = 512 + 16 * (rng.word() % 32) as usize;
            let h = 256 + 16 * (rng.word() % 32) as usize;
            let encoder = if trial % 2 == 0 {
                null_mut()
            } else {
                handle(4)
            };
            let (
                mut splits,
                mut none,
                mut whole,
                mut rects,
                mut bytes,
                mut would_copy,
                mut any,
                mut snaps,
            ) = (0, 0, 0, 0, 0, 0, 0, 250);
            let f = Feedback {
                encoder: &encoder,
                rt: &targets,
                nlc: &1,
                any: &mut any,
                bar: &5,
                tex_bar: &6,
                sub: &7,
                splits: &mut splits,
                none: &mut none,
                whole: &mut whole,
                rects: &mut rects,
                bytes: &mut bytes,
                would_copy: &mut would_copy,
                snaps: &mut snaps,
                ..zeroed()
            };
            let mut cache = Cache {
                snap: handle(6),
                ..zeroed()
            };
            let n = trial % 17;
            let mut region = [Rect::default(); 16];
            for (i, r) in region.iter_mut().take(n).enumerate() {
                *r = Rect {
                    x: (i * 32) as u32,
                    y: 0,
                    right: (i * 32 + 16) as u32,
                    bottom: 32,
                };
            }
            let kind = trial % 8;
            let previous = (kind >= 3).then_some(Previous {
                entry: &mut cache,
                texture: if kind == 3 { handle(7) } else { handle(6) },
                rects: region,
                n,
            });
            let plan = DepthCopy {
                base: null_mut(),
                lv: 2,
                sl: 3,
                shape: Shape {
                    format,
                    ty: D2,
                    width: w,
                    height: h,
                    array: 1,
                    levels: 1,
                },
                bounded: kind != 0,
                sparse: kind == 1,
                previous,
            };
            let skip = kind >= 4 && n == 0;
            let partial = kind >= 4 && !skip;
            assert_eq!(plan.encode(&f, &mut cache), skip);
            assert_eq!(
                (none, rects, whole),
                (
                    u64::from(skip),
                    u64::from(partial),
                    u64::from((1..4).contains(&kind))
                )
            );
            assert_eq!(splits, u64::from(!skip && !encoder.is_null()));
            assert_eq!(any, i32::from(kind >= 2));
            assert_eq!(cache.incremental, any);
            let pixel_count = if kind == 0 {
                0
            } else if kind >= 4 {
                n * 16 * 32
            } else {
                w * h
            };
            assert_eq!(bytes, (pixel_count * bpp) as u64);
            assert_eq!(would_copy, if kind >= 2 { (w * h * bpp) as u64 } else { 0 });
            assert_eq!(cache.sparse, if kind >= 2 { 99 } else { 0 });
            let mut expected = Vec::new();
            if !skip {
                assert_eq!((cache.barrier, cache.texture_barrier, cache.sub), (5, 6, 7));
                expected.extend([Event::Land, Event::Flush, Event::Blit]);
                if partial {
                    expected.extend((0..n).map(|i| Event::Copy(i * 32, 0, 16, 32)));
                } else {
                    expected.push(Event::Copy(0, 0, w, h));
                }
                expected.push(Event::Sync);
            }
            EVENTS.with_borrow_mut(|v| {
                assert_eq!(*v, expected);
                v.clear();
            });
        }
    }
}

// The framework's CPU-only descriptor exercises the same selectors and
// four-byte swizzle ABI as a Metal texture, without opening a device.
#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    #[link_name = "OBJC_CLASS_$_MTLTextureDescriptor"]
    static DESCRIPTOR: u8;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

#[unsafe(export_name = "feo_fb_defer")]
extern "C" fn unexpected_eviction(_object: Id, _release: i32) {
    std::process::abort();
}

fn descriptors(rng: &mut Rng) {
    unsafe {
        let scope = objc_autoreleasePoolPush();
        let class = (&raw const DESCRIPTOR).cast_mut().cast::<c_void>();
        let first = Owned(msg!(class,c"new";Id));
        let second = Owned(msg!(class,c"new";Id));
        let mut cache = Cache {
            snap: first.0,
            view: second.0,
            ..zeroed()
        };
        for i in 0..512 {
            let pf = [250usize, 252, 253, 260][i % 4];
            let width = (rng.word() % 8192 + 1) as usize;
            let height = (rng.word() % 8192 + 1) as usize;
            let ty = [D2, ARRAY][i % 2];
            let swizzle = core::array::from_fn(|_| (rng.word() % 6) as u8);
            msg!(first.0,c"setPixelFormat:",usize=>pf;());
            msg!(first.0,c"setTextureType:",usize=>ty;());
            msg!(first.0,c"setWidth:",usize=>width;());
            msg!(first.0,c"setHeight:",usize=>height;());
            msg!(first.0,c"setSwizzle:",Swizzle=>Swizzle(swizzle);());
            assert_eq!(size(first.0), (width, height, pf));
            assert_eq!(msg!(first.0,c"swizzle";Swizzle).0, swizzle);
            let pinned = depth_view(&mut cache, pf, ty as u8, [2, 3, 4, 5]);
            assert_eq!(pinned.0, first.0);
            cache.format = pf as u32;
            cache.ty = (ty ^ 1) as u8;
            cache.swizzle = swizzle;
            let alt = depth_view(&raw mut cache, pf, cache.ty, swizzle);
            assert_eq!(alt.0, second.0);
        }
        drop((first, second));
        objc_autoreleasePoolPop(scope);
    }
}
