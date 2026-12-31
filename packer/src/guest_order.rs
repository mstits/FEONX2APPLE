//! Strengthen guest ARM64 exclusive accesses on Apple silicon. A stack spill
//! between an exclusive load and store can invalidate the reservation on each
//! retry. Recognize safe exchange loops after applying acquire/release ordering.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    ops::Range,
    path::PathBuf,
};

const ORDER: u32 = 1 << 15;
type Spill = [u32; 4];

#[derive(Default)]
struct Edits {
    ordered: Vec<[u32; 2]>,
    spills: Vec<Spill>,
}

fn unordered(word: u32) -> bool {
    // Match fixed register fields too, excluding CAS and CASP.
    word & 0x3fff_fc00 == 0x085f_7c00 // LDXR, including byte and halfword
        || word & 0xbfff_8000 == 0x887f_0000 // LDXP
        || word & 0x3fe0_fc00 == 0x0800_7c00 // STXR
        || word & 0xbfe0_8000 == 0x8820_0000 // STXP
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}

fn exchange(offset: u32, load: u32, tail: &[u8], order: bool) -> Option<Spill> {
    let width = load >> 30;
    let base = (load >> 5) & 31;
    let result = load & 31;
    if result == 31 || result == base {
        return None;
    }
    let spill = word(tail);
    let frame = (spill >> 5) & 31;
    // Only STR (unsigned immediate) or STUR, through FP or SP, no writeback.
    if (spill & 0x3fc0_0000 != 0x3900_0000 && spill & 0x3fe0_0c00 != 0x3800_0000)
        || !matches!(frame, 29 | 31)
        || spill & 31 != result
    {
        return None;
    }
    let store = word(&tail[4..]);
    // The store can be two words ahead of the scanner. Compare it as it
    // will look after ordering, without a second pass over the image.
    let store = if order { store | ORDER } else { store };
    if store & 0x3fe0_fc00 != 0x0800_fc00 || store >> 30 != width || (store >> 5) & 31 != base {
        return None;
    }
    let status = (store >> 16) & 31;
    let value = store & 31;
    if [31, base, value, frame].contains(&status)
        || value == result
        || [base, result, value, status].contains(&18)
        || word(&tail[8..]) & 0x7fff_ffff != (0x35ff_ffa0 | status)
    {
        return None;
    }
    // SWPAL, original spill, zero success status. The caller adds a NOP.
    let swap = (width << 30) | 0x38e0_8000 | (value << 16) | (base << 5) | result;
    Some([offset, swap, spill, 0x2a1f_03e0 | status])
}

fn branch_delta(w: u32) -> Option<i32> {
    // Sign-extend the immediate in units of instructions.
    let top = w >> 24;
    if (top == 0x54 && w & 0x10 == 0) || top & 0x7e == 0x34 {
        Some(((w << 8) as i32) >> 13) // B.cond, CBZ, CBNZ
    } else if top & 0x7e == 0x36 {
        Some(((w << 13) as i32) >> 18) // TBZ, TBNZ
    } else if top & 0x7c == 0x14 {
        Some(((w << 6) as i32) >> 6) // B, BL
    } else {
        None
    }
}

fn scan(img: &[u8], ranges: &[Range<usize>], order: bool, spills: bool) -> Result<Edits> {
    let mut edits = Edits::default();
    for range in ranges {
        let code = img.get(range.clone()).context("Invalid guest code range")?;
        let skip = (4 - range.start % 4) % 4;
        let Some(aligned) = code.get(skip..) else {
            continue;
        };
        for (i, bytes) in aligned.as_chunks::<4>().0.iter().enumerate() {
            // The six fixed high bits reject most words before decoding.
            if bytes[3] & 0x3f != 8 {
                continue;
            }
            let offset = range.start + skip + 4 * i;
            let mut load = word(bytes);
            if order && unordered(load) {
                load |= ORDER;
                edits.ordered.push([offset as u32, load]);
            }
            if spills
                && load & 0x3fff_fc00 == 0x085f_fc00
                && let Some(tail) = img[offset..range.end].get(4..16)
                && let Some(edit) = exchange(offset as u32, load, tail, order)
            {
                edits.spills.push(edit);
            }
        }
    }
    if edits.spills.is_empty() {
        return Ok(edits);
    }
    // A branch into a candidate's interior must keep the original loop.
    // Never record the destinations of unrelated branches.
    let mut safe: HashSet<_> = edits.spills.iter().map(|edit| edit[0]).collect();
    for range in ranges {
        for at in range.clone().step_by(4) {
            let bytes = img.get(at..at + 4).context("Truncated guest branch")?;
            if let Some(delta) = branch_delta(word(bytes))
                && let Ok(dest) = u32::try_from(at as i64 + 4 * i64::from(delta))
            {
                for distance in [4, 8, 12] {
                    if let Some(start) = dest.checked_sub(distance) {
                        safe.remove(&start);
                    }
                }
            }
        }
    }
    edits.spills.retain(|edit| safe.contains(&edit[0]));
    Ok(edits)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let (order, spills) = match args {
        [mode] if mode == "both" => (true, true),
        [mode] if mode == "order" => (true, false),
        [mode] if mode == "spill" => (false, true),
        _ => bail!("Expected guest-order both, order or spill"),
    };
    // Little-endian u32 counts, then (start, end) pairs and the text prefix.
    let mut input = io::stdin().lock();
    let mut header = [0u8; 8];
    input.read_exact(&mut header)?;
    let count = word(&header) as usize;
    let size = word(&header[4..]) as usize;
    let total = 8 * count + size;
    let mut data = Vec::with_capacity(total.min(4 << 20));
    input.take(total as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() == total, "Invalid guest text length");
    let (bounds, img) = data.split_at(count * 8);
    let ranges: Vec<_> = bounds
        .as_chunks::<8>()
        .0
        .iter()
        .map(|b| word(b) as usize..word(&b[4..]) as usize)
        .collect();
    let edits = scan(img, &ranges, order, spills)?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    out.write_all(&u32::try_from(edits.ordered.len())?.to_le_bytes())?;
    out.write_all(&u32::try_from(edits.spills.len())?.to_le_bytes())?;
    for w in edits
        .ordered
        .into_iter()
        .flatten()
        .chain(edits.spills.into_iter().flatten())
    {
        out.write_all(&w.to_le_bytes())?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_fields_and_ordering() {
        for size in 0..4 {
            for w in [0x085f_7c41, 0x0804_7c41] {
                assert!(unordered(w | size << 30));
                assert!(!unordered(w | size << 30 | ORDER));
            }
        }
        for w in [0x88a4_7c41, 0x4824_7c40, 0x885f_0041, 0x88df_fc41] {
            assert!(!unordered(w));
        }
    }

    #[test]
    fn combined_pass_respects_other_entry_points() -> Result<()> {
        let words: [u32; 5] = [
            0x885f_7c41,
            0xb900_03e1,
            0x8804_7c43,
            0x35ff_ffa4,
            0x17ff_fffe,
        ];
        let image: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let ranges = [0..16, 16..20];
        let all = scan(&image, &ranges, true, true)?;
        assert_eq!(all.ordered, [[0, 0x885f_fc41], [8, 0x8804_fc43]]);
        assert!(all.spills.is_empty());
        let first = scan(&image, &ranges[..1], true, true)?;
        assert_eq!(first.spills, [[0, 0xb8e3_8041, words[1], 0x2a1f_03e4]]);
        assert!(scan(&image, &ranges[..1], false, true)?.spills.is_empty());
        assert!(scan(&image[..15], &ranges[..1], true, true).is_err());
        Ok(())
    }
}
