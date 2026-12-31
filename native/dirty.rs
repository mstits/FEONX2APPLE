//! Read NVN texture change metadata. The tracker keeps the pool pinned
//! through each scan and retains ownership of both append-only log rings.
use std::{
    ffi::c_int,
    slice,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence},
};

pub(crate) const ENTRIES: usize = 4096;

// Layout assertions on both sides of the FFI guard the atomic array stride.
#[repr(C)]
pub(crate) struct Entry {
    pub(crate) seq: AtomicU64,
    pub(crate) page: AtomicUsize,
}
const _: () = {
    assert!(size_of::<Entry>() == 16);
    assert!(align_of::<Entry>() == 8);
    assert!(size_of::<AtomicU64>() == 8);
    assert!(align_of::<AtomicU64>() == 8);
};

/// # Safety
/// The ring contains ENTRIES initialized C atomic records and head remains
/// live. The caller owns cursor and space for up to max_pages distinct words.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_dirty_take(
    ring: *const Entry,
    head: *const AtomicU64,
    cursor: *mut u64,
    pages: *mut usize,
    max_pages: usize,
) -> c_int {
    // SAFETY: head and cursor have the lifetimes specified above.
    let (head, cursor) = unsafe { (&*head, &mut *cursor) };
    let end = head.load(Ordering::Acquire);
    let start = *cursor;
    if start == end {
        return 0;
    }
    if end < start || end - start > ENTRIES.min(max_pages) as u64 || pages.is_null() {
        *cursor = end;
        return -1;
    }
    for ticket in start..end {
        // SAFETY: the mask always selects a slot in the fixed C array.
        let entry = unsafe { &*ring.add(ticket as usize & (ENTRIES - 1)) };
        let expected = ticket + 1;
        let mut observed = entry.seq.load(Ordering::Acquire);
        if observed == expected {
            let addr = entry.page.load(Ordering::Relaxed);
            // Pair the producer's release fence with this check. A wrapped
            // writer may have replaced the page since we saw its sequence.
            fence(Ordering::Acquire);
            observed = entry.seq.load(Ordering::Relaxed);
            if observed == expected {
                // SAFETY: the entire snapshot fits the destination.
                unsafe { pages.add((ticket - start) as usize).write(addr) };
                continue;
            }
        }
        // A writer is still publishing this ticket or already lapped us.
        // In both cases force the caller to rescan its textures.
        *cursor = if observed > expected {
            head.load(Ordering::Acquire)
        } else {
            ticket
        };
        return -1;
    }
    *cursor = end;
    (end - start) as c_int
}

/// # Safety
/// The tracker pins count initialized generation words for the whole call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_dirty_any(
    generations: *const AtomicU64,
    count: usize,
    stamp: u64,
) -> c_int {
    // SAFETY: validated page indices in a single live, pinned allocation.
    let words = unsafe { slice::from_raw_parts(generations, count) };
    words.iter().any(|word| word.load(Ordering::SeqCst) > stamp) as c_int
}

/// # Safety
/// generations is null for a pool born after stamp, otherwise it addresses
/// count pinned generation words from the first page covering addr. page is
/// the host page size. A positive nex requires that many readable ranges.
/// first, if supplied, is a separate writable word.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_dirty_count(
    generations: *const AtomicU64,
    count: usize,
    stamp: u64,
    addr: usize,
    page: usize,
    exceptions: *const [usize; 2],
    nex: c_int,
    first: *mut usize,
) -> usize {
    let base = addr & !(page - 1);
    let words = if generations.is_null() {
        None
    } else {
        // SAFETY: the tracker pins the requested subrange until we return.
        Some(unsafe { slice::from_raw_parts(generations, count) })
    };
    let skipped = if nex > 0 {
        // SAFETY: the caller provides nex pairs, each with two machine words.
        unsafe { slice::from_raw_parts(exceptions, nex as usize) }
    } else {
        &[]
    };

    // A page dirtied by an upload the caller already accounted for must
    // not count even if only one byte is in the excluded interval.
    let dirty = |i: usize| {
        if let Some(words) = words
            && words[i].load(Ordering::SeqCst) <= stamp
        {
            return false;
        }
        let lo = base + i * page;
        skipped.iter().all(|&[a, b]| a >= lo + page || b <= lo)
    };
    let Some(index) = (0..count).find(|&i| dirty(i)) else {
        return 0;
    };
    if !first.is_null() {
        // SAFETY: first was supplied as an exclusive, valid output.
        unsafe { first.write(addr.max(base + index * page)) };
    }
    if skipped.is_empty() {
        // The normal diagnostic case. After finding the first dirty page
        // we no longer need addresses or branches on each dirty result.
        return match words {
            None => count,
            Some(w) => {
                1 + w[index + 1..]
                    .iter()
                    .map(|v| usize::from(v.load(Ordering::SeqCst) > stamp))
                    .sum::<usize>()
            }
        };
    }
    1 + (index + 1..count).filter(|&i| dirty(i)).count()
}
