//! Read-only filesystem and Metal shader archive validation. The host owns the
//! file descriptor and index storage. No packed Rust references or allocation.
use core::slice;

#[inline]
fn word(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}
pub(crate) fn valid_trailer(f: &[u8; 64], base_end: u64, footer_at: u64) -> bool {
    let start = word(f, 24);
    let size = word(f, 32);
    let length = u16::from_le_bytes([f[14], f[15]]) as usize;
    &f[..8] == b"DMMSLTR1"
        && f[8..12] == 1u32.to_le_bytes()
        && (1..=3).contains(&f[12])
        && word(f, 16) == base_end
        && base_end.checked_next_multiple_of(16384) == Some(start)
        && size >= 32
        && start
            .checked_add(size)
            .and_then(|end| end.checked_next_multiple_of(8))
            == Some(footer_at)
        && length <= 24
        && !f[40..40 + length].contains(&0)
        && f[40 + length..].iter().all(|&c| c == 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_trailer(f: *const [u8; 64], base_end: u64, footer_at: u64) -> i32 {
    // SAFETY: a full footer was read into the caller's stack buffer.
    unsafe { f.as_ref() }.is_some_and(|f| valid_trailer(f, base_end, footer_at)) as i32
}

const ENTRY: usize = 24;
pub(crate) fn validate(data: &[u8], count: usize, limit: u64) -> Option<u64> {
    if count == 0 || count > u32::MAX as usize || limit < 32 {
        return None;
    }
    let (entries, pool) = data.split_at_checked(count.checked_mul(ENTRY)?)?;
    let mut next = 1;
    let mut damaged = 0;
    // Directories and their children are breadth-first. Track the next nonempty
    // sibling run while checking entries so ordering needs no second index scan.
    let mut boundary = 1;
    let mut parent = 0;
    let mut previous: &[u8] = &[];
    for (k, x) in entries.as_chunks::<ENTRY>().0.iter().enumerate() {
        let offset = u32::from_le_bytes(x[16..20].try_into().unwrap()) as usize;
        let length = u16::from_le_bytes([x[20], x[21]]) as usize;
        let name = pool.get(offset..offset + length)?;
        if k == 0 {
            if x[22] != 0 || length != 0 {
                return None;
            }
        } else {
            if length == 0
                || length > 768
                || name == b"."
                || name == b".."
                || name.contains(&0)
                || name.contains(&b'/')
            {
                return None;
            }
            if k == boundary {
                previous = &[];
                while boundary == k {
                    // Only use a directory after its child range passed validation.
                    if parent >= k {
                        return None;
                    }
                    let p = &entries[parent * ENTRY..][..ENTRY];
                    if p[22] == 0 {
                        boundary += word(p, 8) as usize
                    }
                    parent += 1;
                }
            }
            if previous >= name {
                return None;
            }
            previous = name;
        }
        let (a, b) = (word(x, 0), word(x, 8));
        match (x[22], x[23]) {
            (0, 0) if a == next && a > k as u64 && a <= count as u64 && b <= count as u64 - a => {
                next += b
            }
            (1, 0..=1) if a >= 32 && a <= limit && b <= limit - a => damaged += u64::from(x[23]),
            _ => return None,
        }
    }
    (next == count as u64).then_some(damaged)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_index(
    data: *const u8,
    size: usize,
    count: usize,
    limit: u64,
    damaged: *mut u64,
) -> i32 {
    if data.is_null() || damaged.is_null() || size > isize::MAX as usize {
        return 0;
    }
    // SAFETY: host passes an exclusively owned, completely read index and a
    // separate writable output slot in romfs_img. No pointers escape.
    let bytes = unsafe { slice::from_raw_parts(data, size) };
    match validate(bytes, count, limit) {
        Some(n) => {
            unsafe { damaged.write(n) };
            1
        }
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_trials() {
        for n in 1..=200usize {
            let mut data = vec![0u8; (n + 1) * ENTRY];
            data[..8].copy_from_slice(&1u64.to_le_bytes());
            data[8..16].copy_from_slice(&(n as u64).to_le_bytes());
            for i in 0..n {
                let j = (i + 1) * ENTRY;
                data[j] = 32;
                data[j + 16..j + 20].copy_from_slice(&((i * 3) as u32).to_le_bytes());
                data[j + 20] = 3;
                data[j + 22] = 1;
                data[j + 23] = (i % 2) as u8;
                data.extend(format!("{i:03}").as_bytes());
            }
            assert_eq!(validate(&data, n + 1, 32), Some((n / 2) as u64));
            assert!(validate(&data[..data.len() - 1], n + 1, 32).is_none());
            *data.last_mut().unwrap() = b'/';
            assert_eq!(validate(&data, n + 1, 32), None);
            data[0] = 0;
            assert_eq!(validate(&data, n + 1, 32), None);
        }
    }
    #[test]
    fn nested_and_duplicate_names() {
        let mut d = vec![0u8; 6 * ENTRY];
        for (i, (a, b)) in [(1, 3), (4, 0), (4, 2), (6, 0), (6, 0), (6, 0)]
            .into_iter()
            .enumerate()
        {
            d[i * ENTRY] = a;
            d[i * ENTRY + 8] = b;
            if i > 0 {
                d[i * ENTRY + 16] = (i - 1) as u8;
                d[i * ENTRY + 20] = 1
            }
        }
        d.extend(b"abcab");
        assert_eq!(validate(&d, 6, 32), Some(0));
        *d.last_mut().unwrap() = b'a';
        assert_eq!(validate(&d, 6, 32), None);
    }
    #[test]
    fn metal_trailer_trials() {
        for n in 1..=200u64 {
            let base = n * 503;
            let mut f = [0u8; 64];
            f[..8].copy_from_slice(b"DMMSLTR1");
            f[8] = 1;
            f[12] = (n % 3 + 1) as u8;
            let len = n as usize % 25;
            f[14] = len as u8;
            f[40..40 + len].fill(b'a');
            let offset = base.next_multiple_of(16384);
            for (at, value) in [(16, base), (24, offset), (32, 32 + n)] {
                f[at..at + 8].copy_from_slice(&value.to_le_bytes())
            }
            let end = (offset + 32 + n).next_multiple_of(8);
            assert!(valid_trailer(&f, base, end));
            assert!(!valid_trailer(&f, base, end - 1));
            f[32..40].fill(255);
            assert!(!valid_trailer(&f, base, end));
        }
    }
}
