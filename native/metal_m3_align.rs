// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vertex snapshots and direct-index visibility for the NVN renderer.
//! The submitter serializes writes to the copy cache. Fences are published
//! separately by the completion thread and must be reloaded on every check.

use core::{
    ffi::{c_char, c_void},
    mem::{offset_of, size_of},
    ptr::{self, null, null_mut},
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicU64,
        Ordering::{Relaxed, SeqCst},
    },
};

type Id = *mut c_void;
type Hit = unsafe extern "C" fn(u64, u64) -> i32;
const MAX_COPY: u64 = 64 << 20;
const UNKNOWN: u32 = 1 << 16;
const ALL: u32 = UNKNOWN - 1;
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Indexed {
    primitive: i32,
    itype: i32,
    count: i32,
    base_vertex: i32,
    base_instance: i32,
    instances: i32,
    buffer: u64,
    indirect: u64,
    multi: u64,
    index: i32,
    pad: i32,
}
#[repr(C)]
struct Arena {
    offset: u64,
    cpu: *mut u8,
    gpu: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Stream {
    address: u64,
    size: u64,
}
#[repr(C)]
struct Vertex {
    attr: Id,
    count: *const i32,
    stride: Id,
    buffers: *const [Stream; 16],
    restart: Id,
}
#[repr(C)]
struct Map {
    keys: Id,
    values: Id,
    key_size: u32,
    capacity: u32,
    count: u32,
}
#[repr(C)]
#[derive(Default, Clone, Copy, Eq, PartialEq, Debug)]
struct Version {
    epoch: u64,
    writes: u64,
    storage: u32,
    pending: i32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Snapshot {
    gpu: u64,
    version: Version,
}
const _: () = {
    assert!(size_of::<Map>() == 32 && offset_of!(Map, count) == 24);
    assert!(size_of::<Arena>() == 24 && size_of::<Snapshot>() == 32);
    assert!(size_of::<Vertex>() == 40 && size_of::<Stream>() == 16);
    assert!(
        size_of::<Indexed>() == 56
            && offset_of!(Indexed, buffer) == 24
            && offset_of!(Indexed, multi) == 40
    );
};

#[repr(C)]
struct Align {
    map: *mut Map,
    epoch: *const u64,
    writes: *const u64,
    storage: *const u32,
    pending: *const i32,
    overflow: *const i32,
    storage_over: *const i32,
    reports: *const i32,
    virtual_fence: *const u64,
    overflow_fence: *const u64,
    done: *const AtomicU64,
    fence: *const AtomicU64,
    copies: *mut u64,
    bytes: *mut u64,
    submission: *const u64,
    generations: *mut [u64; 3],
    mask: *mut u32,
    unaligned: *mut u32,
    needs: *const [u64; 16],
    state: *const Vertex,
    alias: *mut i32,
    red: *const AtomicI32,
    last: Hit,
    storage_hits: Hit,
    sub_hits: Hit,
    live: Hit,
    gpu_live: Hit,
    drained: unsafe extern "C" fn() -> i32,
    written: Hit,
    contents: unsafe extern "C" fn(Id) -> *const u8,
    allocate: unsafe extern "C" fn(usize, *mut Id) -> Arena,
    encoder: unsafe extern "C" fn() -> Id,
    copy: unsafe extern "C" fn(Id, Id, u64, Id, u64, u64),
    pool_gen: unsafe extern "C" fn() -> u64,
    used: unsafe extern "C" fn(Id) -> u32,
    constant_mask: unsafe extern "C" fn() -> u32,
    need: unsafe extern "C" fn(Id, Id, *const Indexed) -> u32,
}
unsafe extern "C" {
    static feo_align: Align;
    fn nvn_hm_get(map: *const c_void, key: *const u8) -> Id;
    fn nvn_hm_put(map: *mut Map, key: *const u64, value: Id) -> Id;
    fn nvn_hm_clear(map: *mut Map, release: unsafe extern "C" fn(Id));
    fn feo_vertex_bias(state: *const Vertex, inputs: Id, count: i32, stream: u32) -> u32;
    fn nvn_sparse_gen() -> u64;
    fn nvn_sparse_read_alias(lo: u64, hi: u64) -> i32;
    fn nvn_sparse_backing_address_hits(addr: u64, n: u64, hit: Hit) -> i32;
    fn nvn_host_readable(addr: u64, size: u64) -> i32;
    fn dm_log(format: *const c_char, ...);
    fn malloc(size: usize) -> Id;
    fn free(data: Id);
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
}
unsafe extern "C" {
    fn mtl_addr(addr: u64, len: u64, buffer: *mut Id, offset: *mut u64) -> i32;
}
unsafe extern "C-unwind" {
    fn mtl_gpu_addr(addr: u64, len: u64, buffer: *mut Id, offset: *mut u64, gpu: *mut u64) -> i32;
}
macro_rules! log {
    ($message:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ",$message,"\0").as_ptr().cast() $(,$arg)*)
    }
}

impl Align {
    unsafe fn version(&self) -> Version {
        unsafe {
            Version {
                epoch: *self.epoch,
                writes: *self.writes,
                storage: *self.storage,
                pending: *self.pending,
            }
        }
    }
    unsafe fn dirty(&self, addr: u64, size: u64, previous: Version, current: Version) -> bool {
        if size == 0 {
            return false;
        }
        let end = addr.wrapping_add(size);
        unsafe {
            *self.overflow != 0
                || *self.storage_over != 0
                || (previous != current
                    && (nvn_sparse_read_alias(addr, end) != 0
                        || (self.storage_hits)(addr, end) != 0))
                || (previous.pending != current.pending
                    && (self.last)(addr, size) >= previous.pending)
        }
    }
    unsafe fn direct_busy(&self, addr: u64, bytes: u64, end: u64) -> bool {
        unsafe {
            (self.last)(addr, bytes) != -1
                || *self.storage_over != 0
                || (self.storage_hits)(addr, end) != 0
                || (self.sub_hits)(addr, end) != 0
                || (self.gpu_live)(addr, end) != 0
        }
    }
    unsafe fn warn_unavailable(&self, addr: u64, size: u64, need: u64) {
        unsafe {
            let key = if need != 0 { 121 } else { 120 };
            if (*self.red.add(key)).fetch_add(1, Relaxed) != 0 {
                return;
            }
            if need != 0 {
                log!(
                    "[RED] a draw reads %llu bytes of the vertex stream at %#llx, bound with %llu: no copy padded with zeros, so Metal reads past the bound range",
                    need,
                    addr,
                    size
                );
            } else {
                log!(
                    "[RED] vertex stream at an address not 4-byte aligned (%#llx, %llu bytes) could not be copied: bound as it is, which Metal reads from the aligned address below",
                    addr,
                    size
                );
            }
        }
    }
    unsafe fn invalidate(&self, memo: bool) {
        unsafe {
            if !memo || (*self.map).count != 0 {
                let generations = [*self.submission, (self.pool_gen)(), nvn_sparse_gen()];
                if *self.generations != generations {
                    nvn_hm_clear(self.map, free);
                }
                *self.generations = generations;
            }
        }
    }
}

// Keep the backing object live even when the blit first has to flush
// pending uploads. The arena holds the destination until GPU completion.
struct Retained(Id);
impl Drop for Retained {
    fn drop(&mut self) {
        unsafe {
            objc_release(self.0);
        }
    }
}

unsafe fn copy_bytes(dst: *mut u8, source: *const u8, len: usize, bound: usize) {
    unsafe {
        if len > bound {
            ptr::write_bytes(dst.add(bound), 0, len - bound);
        }
        if !source.is_null() && bound != 0 {
            ptr::copy_nonoverlapping(source, dst, bound);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vbuf_unaligned(addr: u64, size: u64, need: u64, prepare: i32) -> u64 {
    unsafe {
        let a = &feo_align;
        let key = [addr, size, need];
        let mut slot = nvn_hm_get(a.map.cast(), key.as_ptr().cast()).cast::<Snapshot>();
        if !slot.is_null() {
            if prepare == 0 {
                return (*slot).gpu;
            }
            let version = a.version();
            if !a.dirty(addr, size, (*slot).version, version) {
                (*slot).version = version;
                return (*slot).gpu;
            }
        }
        let len = size.max(need);
        let mut buffer = null_mut();
        let mut offset = 0;
        if len > MAX_COPY || (size != 0 && mtl_addr(addr, size, &mut buffer, &mut offset) == 0) {
            a.warn_unavailable(addr, size, need);
            return 0;
        }
        let src = Retained(objc_retain(buffer));
        let end = addr.wrapping_add(size);
        let mut source = null();
        if size != 0
            && !a.direct_busy(addr, size, end)
            && nvn_sparse_read_alias(addr, end) == 0
            && nvn_host_readable(addr, size) != 0
        {
            let bytes = (a.contents)(src.0);
            if !bytes.is_null() {
                source = bytes.add(offset as usize);
            }
        }
        let gpu_copy = size != 0 && source.is_null();
        if gpu_copy && prepare == 0 {
            log!("FATAL unaligned vertex stream was not prepared before its render encoder");
            std::process::abort();
        }
        let mut output = null_mut();
        let arena = (a.allocate)(len as usize, &mut output);
        copy_bytes(arena.cpu, source, len as usize, size as usize);
        if gpu_copy {
            // The encoder transition lands deferred updates. Mark the alias
            // on both sides because opening the encoder clears its state.
            *a.alias = 1;
            let encoder = Retained(objc_retain((a.encoder)()));
            *a.alias = 1;
            (a.copy)(encoder.0, src.0, offset, output, arena.offset, size);
        }
        *a.copies = (*a.copies).wrapping_add(1);
        *a.bytes = (*a.bytes).wrapping_add(size);
        if slot.is_null() {
            slot = malloc(size_of::<Snapshot>()).cast();
            if slot.is_null() {
                log!("FATAL cannot allocate vertex copy cache entry");
                std::process::abort();
            }
            nvn_hm_put(a.map, key.as_ptr(), slot.cast());
        }
        slot.write(Snapshot {
            gpu: arena.gpu,
            version: a.version(),
        });
        arena.gpu
    }
}

fn unaligned_mask(buffers: &[Stream; 16]) -> u32 {
    buffers.iter().enumerate().fold(0, |mask, (i, b)| {
        mask | (u32::from(b.address & 3 != 0 && b.size != 0) << i)
    })
}
fn candidate_mask(used: u32, need: u32, pull: bool, reflected: bool) -> u32 {
    need | if pull {
        0
    } else if reflected {
        used
    } else {
        ALL
    }
}

unsafe fn prefix_bias(state: *const Vertex, inputs: Id, count: i32, index: u32, b: Stream) -> u32 {
    unsafe {
        let rem = feo_vertex_bias(state, inputs, count, index);
        if rem == 0 {
            return 0;
        }
        let (mut buffer, mut offset, mut gpu) = (null_mut(), 0, 0);
        let address = b.address.wrapping_sub(u64::from(rem));
        let size = b.size.wrapping_add(u64::from(rem));
        if mtl_gpu_addr(address, size, &mut buffer, &mut offset, &mut gpu) != 0 && gpu & 3 == 0 {
            rem
        } else {
            0
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_align_prepare(
    rf: Id,
    inputs: Id,
    count: i32,
    draw: Id,
    indexed: *const Indexed,
    pull: i32,
    allow_bias: i32,
    replay: i32,
) -> u32 {
    unsafe {
        let a = &feo_align;
        let memo = replay != 0;
        let buffers = (*a.state).buffers;
        if memo && *a.unaligned & UNKNOWN != 0 {
            *a.unaligned = unaligned_mask(&*buffers);
        }
        a.invalidate(memo);
        let used = if memo && !indexed.is_null() && draw.is_null() && *a.mask == 0 {
            let used = (a.used)(rf);
            if used & (a.constant_mask)() == 0 {
                used
            } else {
                (a.need)(rf, draw, indexed)
            }
        } else {
            (a.need)(rf, draw, indexed)
        };
        // Pulling already accounts for low address bits, but a short
        // binding must still read zeros beyond its last accessible byte.
        let mut m = candidate_mask(used, *a.mask, pull != 0, !rf.is_null());
        let mut bias = 0;
        while m != 0 {
            let stream = m.trailing_zeros();
            m &= m - 1;
            let b = (*buffers)[stream as usize];
            let need = (*a.needs)[stream as usize];
            if need == 0 {
                if b.address & 3 == 0 || b.size == 0 {
                    continue;
                }
                if allow_bias != 0 && !rf.is_null() {
                    let rem = prefix_bias(a.state, inputs, count, stream, b);
                    if rem != 0 {
                        bias |= rem << (2 * stream);
                        continue;
                    }
                }
            } else {
                static NOTED: AtomicBool = AtomicBool::new(false);
                if !NOTED.load(Relaxed) && !NOTED.swap(true, Relaxed) {
                    log!(
                        "a draw reads %llu bytes of vertex stream %d, bound with %llu: bound as a copy with zeros past the bound range, as Maxwell's fetch reads them",
                        need,
                        stream as i32,
                        b.size
                    );
                }
            }
            vbuf_unaligned(b.address, b.size, need, 1);
        }
        bias
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn index_report_pending(lo: u64, n: u64) -> i32 {
    let end = lo.wrapping_add(n);
    unsafe { i32::from((feo_align.sub_hits)(lo, end) != 0 || (feo_align.live)(lo, end) != 0) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn index_reports_pending(lo: u64, n: u64) -> i32 {
    // Draining GPU writes does not publish host-generated completion
    // reports. Check the physical backing when virtual aliases are absent.
    unsafe {
        let a = &feo_align;
        let done = &*a.done;
        if *a.storage_over != 0 || *a.overflow_fence > done.load(SeqCst) {
            return 1;
        }
        if *a.reports == 0 && done.load(SeqCst) >= (*a.fence).load(SeqCst) {
            return 0;
        }
        if index_report_pending(lo, n) != 0 {
            return 1;
        }
        if *a.virtual_fence > done.load(SeqCst) {
            return nvn_sparse_read_alias(lo, lo.wrapping_add(n));
        }
        nvn_sparse_backing_address_hits(lo, n, index_report_pending)
    }
}
fn index_range(di: &Indexed) -> Option<(u64, u64, u64)> {
    if di.indirect != 0
        || di.multi != 0
        || di.count <= 0
        || di.buffer == 0
        || !(0..=2).contains(&di.itype)
    {
        return None;
    }
    let width = 1u64 << di.itype;
    let len = di.count as u64 * width;
    if di.buffer & (width - 1) != 0 {
        return None;
    }
    Some((di.buffer, len, di.buffer.checked_add(len)?))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn index_cpu_view_(di: *const Indexed, after_drain: i32) -> *const u8 {
    unsafe {
        let Some((addr, bytes, end)) = di.as_ref().and_then(index_range) else {
            return null();
        };
        let a = &feo_align;
        if nvn_sparse_read_alias(addr, end) != 0 {
            if after_drain == 0
                || *a.overflow != 0
                || (a.drained)() == 0
                || (a.written)(addr, bytes) != 0
                || index_reports_pending(addr, bytes) != 0
            {
                return null();
            }
        } else if a.direct_busy(addr, bytes, end) {
            return null();
        }
        let (mut buffer, mut offset) = (null_mut(), 0);
        if mtl_addr(addr, bytes, &mut buffer, &mut offset) == 0
            || nvn_host_readable(addr, bytes) == 0
        {
            return null();
        }
        let src = (a.contents)(buffer);
        if src.is_null() {
            null()
        } else {
            src.add(offset as usize)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_and_zero_fill_preserve_both_guards() {
        let source: [u8; 256] = core::array::from_fn(|i| i as u8);
        for size in 0..=256 {
            for fill in [0, 1, 3, 31, 64] {
                for gpu in [true, false] {
                    let mut output = [0x5au8; 326];
                    let src = if gpu { null() } else { source.as_ptr() };
                    unsafe {
                        copy_bytes(output.as_mut_ptr().add(3), src, size + fill, size);
                    }
                    if gpu {
                        assert!(output[..size + 3].iter().all(|&x| x == 0x5a));
                    } else {
                        assert_eq!(&output[3..size + 3], &source[..size]);
                    }
                    assert!(output[size + 3..size + fill + 3].iter().all(|&x| x == 0));
                    assert!(output[size + fill + 3..].iter().all(|&x| x == 0x5a));
                }
            }
        }
    }
    #[test]
    fn restart_index_ranges_fail_closed() {
        for n in 1..=256 {
            for itype in -1..=3 {
                let valid = (0..=2).contains(&itype);
                let width = 1u64 << itype.clamp(0, 2);
                for low in 0..4 {
                    let index = Indexed {
                        count: n,
                        itype,
                        buffer: 4096 + low,
                        ..Indexed::default()
                    };
                    let got = index_range(&index);
                    assert_eq!(got.is_some(), valid && low % width == 0);
                    if let Some((a, b, c)) = got {
                        assert_eq!(a, index.buffer);
                        assert_eq!(b, width * n as u64);
                        assert_eq!(a.checked_add(b), Some(c));
                    }
                    for bad in [
                        Indexed {
                            indirect: 1,
                            ..index
                        },
                        Indexed { multi: 1, ..index },
                        Indexed { buffer: 0, ..index },
                        Indexed { count: 0, ..index },
                        Indexed {
                            buffer: u64::MAX - width + 1,
                            ..index
                        },
                    ] {
                        assert!(index_range(&bad).is_none());
                    }
                }
            }
        }
    }
    #[test]
    fn pulling_copies_only_short_bindings() {
        for mask in 0..=ALL {
            let need = mask.rotate_left(7) & ALL;
            assert_eq!(candidate_mask(mask, need, false, false), ALL);
            assert_eq!(candidate_mask(mask, need, false, true), mask | need);
            assert_eq!(candidate_mask(mask, need, true, true), need);
            let streams = core::array::from_fn(|i| Stream {
                address: 0x4000 + ((mask as u64 >> i) & 1),
                size: ((need >> i) & 1) as u64,
            });
            assert_eq!(unaligned_mask(&streams), mask & need);
        }
    }
}
