// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Reverse index from written 64 KiB physical blocks to sparse texture tiles.
//! The renderer serializes mutations and owns the index until NvSparse
//! deallocation. Only a hit list that outgrows caller scratch crosses the
//! boundary as a C allocation, released after the sparse upload.

use core::{
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, replace},
    ptr, slice,
};

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn realloc(p: *mut c_void, bytes: usize) -> *mut c_void;
    fn nvn_sparse_pages(pool: *const c_void, a: u64, n: u64, out: *mut *const u8) -> i32;
}

const TILE_SHIFT: u32 = 16;
const PAGE_SHIFT: u32 = 12;
const PAGE_MASK: u64 = (1 << PAGE_SHIFT) - 1;
const NONE: u32 = u32::MAX;

#[cold]
fn fatal(name: &CStr) -> ! {
    unsafe { dm_log(c"[dm] [nvn-mtl] FATAL %s".as_ptr(), name.as_ptr()) };
    std::process::abort()
}

fn reserve<T>(data: &mut Vec<T>, extra: usize, name: &CStr) {
    data.try_reserve_exact(extra)
        .unwrap_or_else(|_| fatal(name));
}

fn heads(n: usize, name: &CStr) -> Vec<u32> {
    let mut result = Vec::new();
    reserve(&mut result, n, name);
    result.resize(n, NONE);
    result
}

#[derive(Clone, Copy)]
struct Node {
    block: u64,
    tile: u32,
    next_block: u32,
    next_tile: u32,
}

struct Index {
    tiles: Vec<u32>,
    buckets: Vec<u32>,
    nodes: Vec<Node>,
    active: u32,
    free: u32,
}

fn bucket(block: u64, capacity: usize) -> usize {
    let hash = block.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (hash >> 32) as usize & (capacity - 1)
}

impl Index {
    // Walk only live nodes. A free node reuses next_block as its free link.
    fn grow_buckets(&mut self) {
        let cap = (2 * self.buckets.len()).max(256);
        let mut new = heads(cap, c"sparse tile physical buckets");
        for &head in &self.buckets {
            let mut cur = head;
            while cur != NONE {
                let node = &mut self.nodes[cur as usize];
                let slot = bucket(node.block, cap);
                let next = node.next_block;
                node.next_block = replace(&mut new[slot], cur);
                cur = next;
            }
        }
        self.buckets = new;
    }

    fn clear(&mut self, tile: u32) {
        let mut cur = replace(&mut self.tiles[tile as usize], NONE);
        while cur != NONE {
            let node = self.nodes[cur as usize];
            let slot = bucket(node.block, self.buckets.len());
            let mut prev = self.buckets[slot];
            if prev == cur {
                self.buckets[slot] = node.next_block;
            } else {
                while prev != NONE {
                    let link = &mut self.nodes[prev as usize].next_block;
                    if *link == cur {
                        *link = node.next_block;
                        break;
                    }
                    prev = *link;
                }
            }
            self.nodes[cur as usize].next_block = replace(&mut self.free, cur);
            self.active -= 1;
            cur = node.next_tile;
        }
    }

    fn add(&mut self, tile: u32, block: u64) {
        if self.active as usize >= self.buckets.len() / 2 {
            self.grow_buckets();
        }
        let slot = bucket(block, self.buckets.len());
        let node = Node {
            block,
            tile,
            next_block: self.buckets[slot],
            next_tile: self.tiles[tile as usize],
        };
        let index = if self.free == NONE {
            let n = self.nodes.len();
            if n == NONE as usize {
                fatal(c"sparse tile physical node limit");
            }
            if n == self.nodes.capacity() {
                reserve(&mut self.nodes, n.max(256), c"sparse tile physical nodes");
            }
            self.nodes.push(node);
            n as u32
        } else {
            let index = self.free;
            self.free = replace(&mut self.nodes[index as usize], node).next_block;
            index
        };
        self.tiles[tile as usize] = index;
        self.buckets[slot] = index;
        self.active += 1;
    }

    // Several guest pages may point into the same block, even when separated
    // by holes or pages mapped elsewhere. Keep just one reverse link.
    fn add_pages(&mut self, tile: u32, pages: &[*const u8]) {
        let mut last = u64::MAX;
        'page: for &page in pages {
            if page.is_null() {
                continue;
            }
            let block = (page as u64) >> TILE_SHIFT;
            if block == last {
                continue;
            }
            last = block;
            let mut cur = self.tiles[tile as usize];
            while cur != NONE {
                let node = &self.nodes[cur as usize];
                if node.block == block {
                    continue 'page;
                }
                cur = node.next_tile;
            }
            self.add(tile, block);
        }
    }

    fn hits<'a>(&'a self, blocks: &'a [u64]) -> impl Iterator<Item = u32> + 'a {
        blocks.iter().flat_map(move |&block| {
            let mut cur = self.buckets[bucket(block, self.buckets.len())];
            core::iter::from_fn(move || {
                while cur != NONE {
                    let node = &self.nodes[cur as usize];
                    cur = node.next_block;
                    if node.block == block {
                        return Some(node.tile);
                    }
                }
                None
            })
        })
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_sp_pidx_new(count: usize) -> *mut Index {
    Box::into_raw(Box::new(Index {
        tiles: heads(count, c"sparse tile physical index"),
        buckets: Vec::new(),
        nodes: Vec::new(),
        active: 0,
        free: NONE,
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_sp_pidx_drop(index: *mut Index) {
    if !index.is_null() {
        drop(unsafe { Box::from_raw(index) });
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_sp_pidx_clear(index: Option<&mut Index>, tile: u32) -> u32 {
    let Some(index) = index else { return 0 };
    index.clear(tile);
    index.active
}

#[unsafe(no_mangle)]
extern "C" fn feo_sp_pidx_set_contig(index: Option<&mut Index>, tile: u32, address: usize) -> u32 {
    let Some(index) = index else { return 0 };
    index.clear(tile);
    let first = address >> TILE_SHIFT;
    let last = address.wrapping_add((1 << TILE_SHIFT) - 1) >> TILE_SHIFT;
    index.add(tile, first as u64);
    if last != first {
        index.add(tile, last as u64);
    }
    index.active
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_sp_pidx_set_vrange(
    index: Option<&mut Index>,
    tile: u32,
    pool: *const c_void,
    address: u64,
    len: u64,
) -> u32 {
    let Some(index) = index else { return 0 };
    index.clear(tile);
    if len == 0 {
        return index.active;
    }
    let lo = address & !PAGE_MASK;
    let hi = address.wrapping_add(len).wrapping_add(PAGE_MASK) & !PAGE_MASK;
    let bytes = hi.wrapping_sub(lo);
    let n = (bytes >> PAGE_SHIFT) as usize;
    let mut stack = [MaybeUninit::<*const u8>::uninit(); 64];
    let mut heap = Vec::new();
    let pages = if n <= stack.len() {
        stack.as_mut_ptr().cast::<*const u8>()
    } else {
        reserve(&mut heap, n, c"sparse tile physical pages");
        heap.as_mut_ptr()
    };
    // Success initializes one pointer per aligned page, with nulls for holes.
    if unsafe { nvn_sparse_pages(pool, lo, bytes, pages) } != 0 {
        index.add_pages(tile, unsafe { slice::from_raw_parts(pages, n) });
    }
    index.active
}

fn sort_unique<T: Copy + Ord>(data: &mut [T]) -> usize {
    if data.len() <= 1 {
        return data.len();
    }
    data.sort_unstable();
    let mut used = 1;
    for i in 1..data.len() {
        if data[i] != data[used - 1] {
            data[used] = data[i];
            used += 1;
        }
    }
    used
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sp_dedup_blks(pages: *const usize, count: i32, blocks: *mut u64) -> i32 {
    if count <= 0 {
        return 0;
    }
    let mut n = 0;
    let mut last = u64::MAX;
    for &page in unsafe { slice::from_raw_parts(pages, count as usize) } {
        let block = (page >> TILE_SHIFT) as u64;
        if block != last {
            unsafe { blocks.add(n).write(block) };
            last = block;
            n += 1;
        }
    }
    sort_unique(unsafe { slice::from_raw_parts_mut(blocks, n) }) as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_sp_pidx_has_any(
    index: Option<&Index>,
    blocks: *const u64,
    count: i32,
) -> i32 {
    let Some(index) = index.filter(|index| index.active != 0 && count > 0) else {
        return 0;
    };
    let blocks = unsafe { slice::from_raw_parts(blocks, count as usize) };
    index.hits(blocks).next().is_some() as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_sp_pidx_collect(
    index: Option<&Index>,
    blocks: *const u64,
    count: i32,
    stack: *mut u32,
    mut capacity: usize,
    out: *mut *mut u32,
) -> usize {
    unsafe { out.write(stack) };
    let Some(index) = index.filter(|index| index.active != 0 && count > 0) else {
        return 0;
    };
    let blocks = unsafe { slice::from_raw_parts(blocks, count as usize) };
    let mut data = stack;
    let mut len = 0;
    for tile in index.hits(blocks) {
        if len == capacity {
            // Grow before deduplication, preserving which caller owns the list.
            if capacity > isize::MAX as usize / (2 * size_of::<u32>()) {
                fatal(c"sparse dirty tile list");
            }
            capacity = (2 * capacity).max(1);
            let old = if data == stack { ptr::null_mut() } else { data };
            let next = unsafe { realloc(old.cast(), capacity * size_of::<u32>()) }.cast::<u32>();
            if next.is_null() {
                fatal(c"sparse dirty tile list");
            }
            if data == stack && len != 0 {
                unsafe { ptr::copy_nonoverlapping(stack, next, len) };
            }
            data = next;
        }
        unsafe { data.add(len).write(tile) };
        len += 1;
    }
    unsafe { out.write(data) };
    if len < 2 {
        return len;
    }
    sort_unique(unsafe { slice::from_raw_parts_mut(data, len) })
}
