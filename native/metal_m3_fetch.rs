// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Resolve guest vertex streams in a single pass, with the same range proof
//! shared by native stage-in and vertex pulling. The two-way translation cache
//! also backs index, uniform and storage buffer address lookups.
use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

type Obj = *mut c_void;
type Arg = *const c_void;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Page {
    lo: u64,
    hi: u64,
    base: u64,
    buffer: Obj,
    gpu: u64,
    len: u64,
    generation: u64,
    end: u64,
    reach: i32,
    flags: u32,
    whole: u8,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Way {
    generation: u64,
    page: Page,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Memo {
    address: u64,
    size: u64,
    gpu: u64,
    generation: u64,
    page: Page,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Buffer {
    address: u64,
    size: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Stream {
    stride: u32,
    divisor: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Pull {
    base: u64,
    stream: Stream,
}

#[repr(C)]
struct Cache {
    ways: *mut [Way; 2],
    alternate: *mut u8,
    generation: *const AtomicU64,
}

const _: () = {
    assert!(
        size_of::<Page>() == 80 && offset_of!(Page, end) == 56 && offset_of!(Page, reach) == 64
    );
    assert!(size_of::<Memo>() == 112 && size_of::<Way>() == 88);
    assert!(size_of::<Buffer>() == 16 && size_of::<Stream>() == 8 && size_of::<Pull>() == 16);
};

impl Page {
    #[inline]
    fn contains(&self, addr: u64, len: u64, cache: &Cache) -> bool {
        if !(self.lo..self.hi).contains(&addr) {
            return false;
        }
        if len != u64::MAX {
            return addr.checked_add(len).is_some_and(|end| end <= self.end);
        }
        // Short and cross-segment mappings cannot prove a whole-pool read.
        !matches!(self.reach, 2 | 3)
            && (self.generation == 0
                || self.generation == unsafe { (*cache.generation).load(Ordering::Acquire) })
    }

    #[inline]
    fn translate(&self, addr: u64) -> u64 {
        self.gpu.wrapping_add(addr.wrapping_sub(self.base))
    }
}

impl Cache {
    #[inline]
    fn set(addr: u64) -> usize {
        ((addr >> 22).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize
    }

    #[inline]
    unsafe fn lookup(&self, generation: u64, addr: u64, len: u64) -> Option<&Page> {
        let ways = unsafe { &*self.ways.add(Self::set(addr)) };
        ways.iter()
            .find(|w| w.generation == generation && w.page.contains(addr, len, self))
            .map(|w| &w.page)
    }

    unsafe fn insert(&self, generation: u64, addr: u64, page: Page) {
        let set = Self::set(addr);
        let ways = unsafe { &mut *self.ways.add(set) };
        // Update an existing mapping before considering an invalid way. On
        // a full set, alternate between victims, starting at the second way.
        let i = ways
            .iter()
            .position(|w| {
                w.generation == generation && (w.page.lo, w.page.hi) == (page.lo, page.hi)
            })
            .or_else(|| ways.iter().position(|w| w.generation != generation))
            .unwrap_or_else(|| unsafe {
                let bit = self.alternate.add(set);
                *bit ^= 1;
                *bit as usize
            });
        ways[i] = Way { generation, page };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fetch_lookup(
    cache: *const Cache,
    generation: u64,
    addr: u64,
    len: u64,
    gpu: *mut u64,
) -> *const Page {
    unsafe {
        let Some(pc) = (*cache).lookup(generation, addr, len) else {
            return ptr::null();
        };
        *gpu = pc.translate(addr);
        pc
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fetch_insert(
    cache: *const Cache,
    generation: u64,
    addr: u64,
    pc: *const Page,
) {
    unsafe { (*cache).insert(generation, addr, *pc) }
}

#[repr(C)]
struct State {
    cache: *const Cache,
    memo: *mut Memo,
    buffers: *const Buffer,
    streams: *const Stream,
    need: *const u64,
    need_mask: *const u32,
    unaligned_mask: *const u32,
    prefix_mask: *mut u32,
    prefix: *mut u64,
    clean: *mut u64,
    dirty: *mut u32,
    zero_gpu: *mut u64,
    resolve: *mut u64,
    reuse: *mut u64,
    set: *mut u64,
    skip: *mut u64,
    table: *mut u64,
    strides: *mut u32,
    valid: *mut u32,
    stride_valid: *mut u32,
    unaligned: unsafe extern "C" fn(u64, u64, u64, i32) -> u64,
    address: unsafe extern "C" fn(u64, u64, *mut Obj, *mut u64, *mut u64) -> i32,
    page: unsafe extern "C" fn(u64, u64) -> *const Page,
    span: unsafe extern "C" fn(u64, *mut u64, *mut u64) -> i32,
    bytes: unsafe extern "C" fn(i32, Arg, Arg, Arg) -> u64,
    note: unsafe extern "C" fn(i32, u64, u64, u64, i32),
    bind: unsafe extern "C" fn(Obj, usize, u64, u32),
    bind_zero: unsafe extern "C" fn(Obj, usize, u64),
    commit: unsafe extern "C" fn(*mut u64, *mut u64, u32),
    constants: unsafe extern "C" fn() -> u64,
    check: unsafe extern "C" fn(u64, *const c_char, isize),
}

struct Draw<'a> {
    state: &'a State,
    shader: Arg,
    draw: Arg,
    indexed: Arg,
    generation: u64,
    replay: bool,
    used: u32,
}

#[derive(Debug, PartialEq)]
enum Source {
    Regular(u64),
    Immediate(u64),
    Missing,
}

impl Draw<'_> {
    #[inline]
    unsafe fn resolve(&self, i: usize, addr: u64, len: u64, pulling: bool) -> Source {
        unsafe {
            let s = self.state;
            let m = s.memo.add(i);
            let cache = &*s.cache;
            if (*m).generation == self.generation {
                if (!pulling || self.replay) && (*m).address == addr && (*m).size == len {
                    if !pulling {
                        *s.reuse += 1;
                    }
                    return Source::Regular((*m).gpu);
                }
                if self.replay && len <= u64::MAX - addr && (*m).page.contains(addr, len, cache) {
                    let gpu = (*m).page.translate(addr);
                    (*m).address = addr;
                    (*m).size = len;
                    (*m).gpu = gpu;
                    if !pulling {
                        *s.reuse += 1;
                    }
                    return Source::Regular(gpu);
                }
            }

            if self.replay
                && let Some(&page) = cache.lookup(self.generation, addr, len)
            {
                let gpu = page.translate(addr);
                *m = Memo {
                    address: addr,
                    size: len,
                    gpu,
                    generation: self.generation,
                    page,
                };
                if !pulling {
                    *s.reuse += 1;
                }
                return Source::Regular(gpu);
            }

            let mut buffer = ptr::null_mut();
            let mut offset = 0;
            let mut gpu = 0;
            if !pulling {
                *s.resolve += 1;
            }
            if (s.address)(addr, len, &mut buffer, &mut offset, &mut gpu) == 0 {
                if !pulling {
                    (*m).address = 0;
                    (*m).page.hi = 0;
                }
                return self.short_stream(i, addr, len, pulling);
            }
            if self.replay || !pulling {
                (*m).address = addr;
                (*m).size = len;
                (*m).gpu = gpu;
                (*m).generation = self.generation;
            }
            if self.replay {
                let pc = (s.page)(addr, len);
                if !pc.is_null() && (*pc).buffer == buffer {
                    (*m).page = *pc;
                    cache.insert(self.generation, addr, *pc);
                } else {
                    (*m).page.hi = 0;
                }
            }
            Source::Regular(gpu)
        }
    }

    #[cold]
    unsafe fn short_stream(&self, i: usize, addr: u64, len: u64, pulling: bool) -> Source {
        unsafe {
            if addr & 3 != 0 || (!pulling && self.used & (1 << i) == 0) {
                return Source::Missing;
            }
            let s = self.state;
            let bytes = (s.bytes)(i as i32, self.shader, self.draw, self.indexed);
            let mapped = if bytes != 0 {
                if bytes >= len {
                    return Source::Missing;
                }
                if pulling {
                    // The pulling shader loads whole words.
                    let Some(n) = bytes.checked_add(3) else {
                        return Source::Missing;
                    };
                    n & !3
                } else {
                    bytes
                }
            } else {
                let (mut lo, mut hi) = (0, 0);
                if (s.span)(addr, &mut lo, &mut hi) == 0 || hi <= addr || hi - addr >= len {
                    return Source::Missing;
                }
                hi - addr
            };
            let mut buffer = ptr::null_mut();
            let mut offset = 0;
            let mut gpu = 0;
            if (s.address)(addr, mapped, &mut buffer, &mut offset, &mut gpu) == 0 {
                return Source::Missing;
            }
            if !pulling {
                *s.prefix_mask |= 1 << i;
                *s.prefix.add(i) = mapped;
                (s.note)(i as i32, addr, mapped, len, i32::from(bytes == 0));
            }
            Source::Immediate(gpu)
        }
    }
}

#[derive(Default)]
struct Batch {
    gpu: [u64; 16],
    packed: [u64; 16],
    count: usize,
}

impl Batch {
    #[inline]
    unsafe fn record(&mut self, s: &State, slot: usize, gpu: u64, stride: u32) {
        unsafe {
            let bit = 1u32 << slot;
            if gpu < 0x10_0000 {
                (s.check)(gpu, c"vertex table slot".as_ptr(), slot as isize);
            }
            if *s.valid & *s.stride_valid & bit != 0
                && *s.table.add(slot) == gpu
                && *s.strides.add(slot) == stride
            {
                *s.skip += 1;
                return;
            }
            *s.table.add(slot) = gpu;
            *s.strides.add(slot) = stride;
            *s.valid |= bit;
            *s.stride_valid |= bit;
            *s.set += 1;
            self.gpu[self.count] = gpu;
            self.packed[self.count] = u64::from(stride) | ((slot as u64) << 32);
            self.count += 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fetch_bind(
    state: *const State,
    encoder: Obj,
    shader: Arg,
    used: u32,
    generation: u64,
    replay: i32,
    draw: Arg,
    indexed: Arg,
    bias: u32,
    record: i32,
) -> i32 {
    unsafe {
        let s = &*state;
        let d = Draw {
            state: s,
            shader,
            draw,
            indexed,
            used,
            generation,
            replay: replay != 0,
        };
        let want = if shader.is_null() { 0xffff } else { used };
        if *s.clean != generation {
            *s.dirty = 0xffff;
            *s.clean = generation;
        }
        let fast = d.replay
            && *s.need_mask == 0
            && *s.unaligned_mask & (0x10000 | want) == 0
            && *s.prefix_mask == 0;
        let mut pending = if fast { want & *s.dirty } else { want };
        *s.prefix_mask = 0;
        let mut batch = Batch::default();
        let mut bad = -1;
        while pending != 0 {
            let i = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            let b = *s.buffers.add(i);
            let mut addr = b.address;
            if addr == 0 {
                if d.replay {
                    *s.dirty &= !(1 << i);
                }
                continue;
            }
            let slot = if i < 14 { 16 + i } else { i };
            let stride = (*s.streams.add(i)).stride;
            let mut len = b.size.max(1);
            if bias != 0 || !fast {
                let rem = u64::from((bias >> (2 * i)) & 3);
                let need = *s.need.add(i);
                if rem != 0 {
                    addr = addr.wrapping_sub(rem);
                    len = len.wrapping_add(rem);
                } else if (addr & 3 != 0 && b.size != 0) || need != 0 {
                    let copy = (s.unaligned)(addr, b.size, need, 0);
                    if copy != 0 {
                        (*s.memo.add(i)).address = 0;
                        (s.bind)(encoder, slot, copy, stride);
                        continue;
                    }
                }
            }
            match d.resolve(i, addr, len, false) {
                Source::Immediate(gpu) => (s.bind)(encoder, slot, gpu, stride),
                Source::Missing => {
                    if bad < 0 && used & (1 << i) != 0 {
                        bad = i as i32;
                    }
                }
                Source::Regular(gpu) => {
                    if record != 0 {
                        batch.record(s, slot, gpu, stride);
                    } else {
                        (s.bind)(encoder, slot, gpu, stride);
                    }
                    if d.replay {
                        *s.dirty &= !(1 << i);
                    }
                }
            }
        }
        if batch.count != 0 {
            (s.commit)(
                batch.gpu.as_mut_ptr(),
                batch.packed.as_mut_ptr(),
                batch.count as u32,
            );
        }
        if *s.zero_gpu == 0 {
            *s.zero_gpu = (s.constants)();
        }
        if *s.valid & (1 << 30) == 0 || *s.table.add(30) != *s.zero_gpu {
            (s.bind_zero)(encoder, 30, *s.zero_gpu);
        } else {
            *s.skip += 1;
        }
        bad
    }
}

#[repr(C)]
struct PullPlan {
    low: [u32; 16],
    nonzero: u32,
    invalid: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fetch_pull(
    state: *const State,
    output: *mut Pull,
    shader: Arg,
    want: u32,
    generation: u64,
    replay: i32,
    draw: Arg,
    indexed: Arg,
    plan: *mut PullPlan,
) {
    unsafe {
        let s = &*state;
        let d = Draw {
            state: s,
            shader,
            draw,
            indexed,
            generation,
            replay: replay != 0,
            used: want,
        };
        output.write_bytes(0, 16);
        (*plan) = PullPlan {
            low: [0; 16],
            nonzero: 0,
            invalid: 0,
        };
        let mut pending = want;
        while pending != 0 {
            let i = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            let b = *s.buffers.add(i);
            if b.address == 0 {
                continue;
            }
            let need = *s.need.add(i);
            let copy = if need == 0 {
                0
            } else {
                (s.unaligned)(b.address, b.size, need, 0)
            };
            let gpu = if copy != 0 {
                copy
            } else {
                match d.resolve(i, b.address, b.size.max(1), true) {
                    Source::Regular(gpu) | Source::Immediate(gpu) => gpu,
                    Source::Missing => {
                        (*plan).invalid = 1;
                        continue;
                    }
                }
            };
            output.add(i).write(Pull {
                base: gpu & !3,
                stream: *s.streams.add(i),
            });
            (*plan).low[i] = (gpu & 3) as u32;
            (*plan).invalid |= (gpu & 3) as u32;
            (*plan).nonzero |= 1 << i;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translations_follow_generation_mapping_and_end() {
        let mut ways = vec![[Way::default(); 2]; 256];
        let mut alternate = [0u8; 256];
        let generation = AtomicU64::new(15);
        let cache = Cache {
            ways: ways.as_mut_ptr(),
            alternate: alternate.as_mut_ptr(),
            generation: &generation,
        };
        for round in 1..=1024u64 {
            let addr = round << 22;
            let page = Page {
                lo: addr,
                hi: addr + 4096,
                base: addr,
                gpu: addr + 64,
                len: 4096,
                end: addr + 4096,
                generation: 15,
                reach: (round % 4) as i32,
                ..Page::default()
            };
            let mut gpu = 0;
            unsafe {
                feo_fetch_insert(&cache, round, addr, &page);
                assert!(!feo_fetch_lookup(&cache, round, addr + 4, 4092, &mut gpu).is_null());
                assert_eq!(gpu, addr + 68);
                assert!(feo_fetch_lookup(&cache, round, addr + 4, 4093, &mut gpu).is_null());
                assert!(feo_fetch_lookup(&cache, round + 1, addr, 4, &mut gpu).is_null());
                assert_eq!(
                    feo_fetch_lookup(&cache, round, addr, u64::MAX, &mut gpu).is_null(),
                    round % 4 >= 2
                );
                generation.store(16, Ordering::Release);
                assert!(feo_fetch_lookup(&cache, round, addr, u64::MAX, &mut gpu).is_null());
                assert!(!feo_fetch_lookup(&cache, round, addr, 4, &mut gpu).is_null());
                generation.store(15, Ordering::Release);
                // Same 4 MiB chunk, three distinct pages. The third evicts
                // one way without changing the set's other translation.
                for i in 1..3 {
                    let p = Page {
                        lo: addr + i * 4096,
                        hi: addr + (i + 1) * 4096,
                        end: addr + (i + 1) * 4096,
                        ..page
                    };
                    feo_fetch_insert(&cache, round, p.lo, &p);
                }
                let hits = (0..3)
                    .filter(|i| cache.lookup(round, addr + i * 4096, 4).is_some())
                    .count();
                assert_eq!(hits, 2);
                assert!(cache.lookup(round, addr + 8192, 4).is_some());
            }
        }
    }
}
