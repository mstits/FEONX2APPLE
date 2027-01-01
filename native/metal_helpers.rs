// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// The NVN replay caches and texture poller use separate, nonpersistent hashes.
// Keep the exact probe sequence and slot layout. The renderer walks the arrays
// directly, supplies synchronization, owns the values and eventually frees both
// arrays with free(). Keys and texture ranges can start at any byte.
use core::{ffi::c_void, ptr};

const SEED: u64 = 0x9e37_79b9_7f4a_7c15;

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_ft_hash(mut data: *const u8, mut len: usize) -> u64 {
    const K1: u64 = 0x87c3_7b91_1142_53d5;
    const K2: u64 = 0x4cf5_ad43_2745_937f;
    if data.is_null() && len != 0 {
        return 0;
    }
    let mut hash = SEED ^ len as u64;
    // Eight independent multiplications per cache line keep the poll loop
    // off a single dependency chain on Apple silicon.
    if len >= 64 {
        let mut lanes = [
            hash,
            0xbf58_476d_1ce4_e5b9,
            0x94d0_49bb_1331_11eb,
            0xd6e8_feb8_6659_fd93,
            0xff51_afd7_ed55_8ccd,
            0xc4ce_b9fe_1a85_ec53,
            0x2545_f491_4f6c_dd1d,
            0x9fb2_1c65_1e98_df25,
        ];
        while len >= 64 {
            let words = unsafe { data.cast::<[u64; 8]>().read_unaligned() };
            for (lane, word) in lanes.iter_mut().zip(words) {
                *lane = (*lane ^ word).wrapping_mul(K1).rotate_left(31);
            }
            data = unsafe { data.add(64) };
            len -= 64;
        }
        hash = lanes[0];
        for lane in &lanes[1..] {
            hash = hash.rotate_left(31).wrapping_mul(K2) ^ lane;
        }
        hash = hash.wrapping_mul(K2);
    }
    while len >= 8 {
        let word = unsafe { data.cast::<u64>().read_unaligned() };
        hash = (hash ^ word.wrapping_mul(K1))
            .rotate_left(31)
            .wrapping_mul(K2);
        data = unsafe { data.add(8) };
        len -= 8;
    }
    for i in 0..len {
        let byte = unsafe { data.add(i).read() };
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
    }
    hash ^ (hash >> 29)
}

type Value = *mut c_void;
#[repr(C)]
pub(crate) struct Map {
    pub(crate) keys: *mut u8,
    pub(crate) vals: *mut Value,
    pub(crate) klen: u32,
    pub(crate) cap: u32,
    pub(crate) n: u32,
}
const _: () = {
    assert!(size_of::<Map>() == 32);
    assert!(core::mem::offset_of!(Map, klen) == 16);
    assert!(core::mem::offset_of!(Map, n) == 24);
};

unsafe extern "C" {
    fn malloc(len: usize) -> *mut c_void;
    fn calloc(count: usize, len: usize) -> *mut u8;
    fn free(p: *mut c_void);
    fn memcmp(a: *const c_void, b: *const c_void, len: usize) -> i32;
}

#[inline(always)]
fn mix(hash: u64, word: u64) -> u64 {
    let h = (hash ^ word).wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 32)
}

#[inline(always)]
fn finish(hash: u64) -> u64 {
    let h = (hash ^ (hash >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

#[inline]
unsafe fn key_hash(mut key: *const u8, mut len: usize) -> u64 {
    let mut hash = SEED ^ len as u64;
    while len >= 8 {
        hash = mix(hash, unsafe { key.cast::<u64>().read_unaligned() });
        key = unsafe { key.add(8) };
        len -= 8;
    }
    if len != 0 {
        let mut tail = 0_u64;
        unsafe { ptr::copy_nonoverlapping(key, ptr::from_mut(&mut tail).cast(), len) };
        hash = (hash ^ tail).wrapping_mul(0xff51_afd7_ed55_8ccd);
    }
    finish(hash)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_hm_hash(key: *const u8, len: u32) -> u64 {
    if key.is_null() && len != 0 {
        return 0;
    }
    unsafe { key_hash(key, len as usize) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_hm_init(map: *mut Map, len: u32) {
    if !map.is_null() {
        unsafe {
            map.write_bytes(0, 1);
            (*map).klen = len;
        }
    }
}

impl Map {
    #[inline]
    unsafe fn key(&self, slot: usize) -> *mut u8 {
        unsafe { self.keys.add(slot * self.klen as usize) }
    }

    // Occupancy stays at or below 75%, guaranteeing an empty slot. Return
    // the existing slot or the end of the probe chain for a new key.
    #[inline]
    unsafe fn probe(&self, key: *const u8) -> usize {
        // Serial numbers, pool pointers and spatial cells use one word.
        if self.klen == 8 {
            return unsafe { self.probe_words::<1>(key) };
        }
        let len = self.klen as usize;
        let mask = self.cap as usize - 1;
        let mut slot = unsafe { key_hash(key, len) } as usize & mask;
        unsafe {
            while !self.vals.add(slot).read().is_null() {
                if memcmp(self.key(slot).cast(), key.cast(), len) == 0 {
                    break;
                }
                slot = (slot + 1) & mask;
            }
        }
        slot
    }

    // Keep the variable-length comparison's stack frame off the common path.
    #[inline(never)]
    unsafe fn get_bytes(&self, key: *const u8) -> Value {
        unsafe { self.vals.add(self.probe(key)).read() }
    }

    // Common serial and resource keys fit entirely in registers. Keep them
    // loaded across collisions and avoid variable-length memcmp per probe.
    #[inline(always)]
    unsafe fn probe_words<const N: usize>(&self, key: *const u8) -> usize {
        let words: [u64; N] =
            core::array::from_fn(|i| unsafe { key.cast::<u64>().add(i).read_unaligned() });
        let hash = words.into_iter().fold(SEED ^ (N * 8) as u64, mix);
        let mask = self.cap as usize - 1;
        let mut slot = finish(hash) as usize & mask;
        loop {
            let value = unsafe { self.vals.add(slot).read() };
            let stored = unsafe { self.keys.cast::<u64>().add(slot * N) };
            if value.is_null()
                || (0..N).all(|i| unsafe { stored.add(i).read_unaligned() == words[i] })
            {
                return slot;
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline(always)]
    unsafe fn get_words<const N: usize>(&self, key: *const u8) -> Value {
        unsafe { self.vals.add(self.probe_words::<N>(key)).read() }
    }

    unsafe fn insert(&mut self, key: *const u8, value: Value) -> Value {
        unsafe {
            let slot = self.probe(key);
            let old = self.vals.add(slot).replace(value);
            if old.is_null() {
                ptr::copy_nonoverlapping(key, self.key(slot), self.klen as usize);
                self.n += 1;
            }
            old
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_hm_get(map: *const Map, key: *const u8) -> Value {
    let Some(map) = (unsafe { map.as_ref() }) else {
        return ptr::null_mut();
    };
    if map.n == 0 || key.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        match map.klen {
            8 => map.get_words::<1>(key),
            16 => map.get_words::<2>(key),
            24 => map.get_words::<3>(key),
            _ => map.get_bytes(key),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_hm_grow(map: *mut Map) {
    let Some(map) = (unsafe { map.as_mut() }) else {
        return;
    };
    let cap = match map.cap {
        0 => 64,
        old => old.checked_mul(2).unwrap_or_else(|| std::process::abort()),
    };
    let mut next = Map {
        keys: unsafe { malloc((cap as usize * map.klen as usize).max(1)).cast() },
        vals: unsafe { calloc(cap as usize, size_of::<Value>()).cast() },
        klen: map.klen,
        cap,
        n: 0,
    };
    if next.keys.is_null() || next.vals.is_null() {
        std::process::abort();
    }
    unsafe {
        for slot in 0..map.cap as usize {
            let value = map.vals.add(slot).read();
            if !value.is_null() {
                next.insert(map.key(slot), value);
            }
        }
        free(map.keys.cast());
        free(map.vals.cast());
    }
    *map = next;
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_hm_put(map: *mut Map, key: *const u8, value: Value) -> Value {
    if map.is_null() || key.is_null() || value.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        if (*map).n >= (*map).cap / 4 * 3 {
            nvn_hm_grow(map);
        }
        (*map).insert(key, value)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_hm_del(map: *mut Map, key: *const u8) -> Value {
    let Some(map) = (unsafe { map.as_mut() }) else {
        return ptr::null_mut();
    };
    if map.n == 0 || key.is_null() {
        return ptr::null_mut();
    }
    let mask = map.cap as usize - 1;
    let len = map.klen as usize;
    unsafe {
        let mut hole = map.probe(key);
        let old = map.vals.add(hole).read();
        if old.is_null() {
            return old;
        }
        let mut scan = hole;
        loop {
            scan = (scan + 1) & mask;
            let value = map.vals.add(scan).read();
            if value.is_null() {
                break;
            }
            // Move an entry back only if its probe would cross the hole.
            // Masked distances also handle chains wrapping past slot zero.
            let home = key_hash(map.key(scan), len) as usize & mask;
            if (scan.wrapping_sub(home) & mask) >= (scan.wrapping_sub(hole) & mask) {
                ptr::copy_nonoverlapping(map.key(scan), map.key(hole), len);
                map.vals.add(hole).write(value);
                hole = scan;
            }
        }
        map.vals.add(hole).write(ptr::null_mut());
        map.n -= 1;
        old
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_hm_clear(
    map: *mut Map,
    release: Option<unsafe extern "C" fn(Value)>,
) {
    if map.is_null() {
        return;
    }
    // Release callbacks can inspect the renderer. No Rust borrow of its map
    // or values may span a callback.
    unsafe {
        for slot in 0..(*map).cap as usize {
            let value = (*map).vals.add(slot).read();
            if !value.is_null() {
                if let Some(release) = release {
                    release(value);
                }
                (*map).vals.add(slot).write(ptr::null_mut());
            }
        }
        (*map).n = 0;
    }
}
