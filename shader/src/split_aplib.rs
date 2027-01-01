//! Byte codecs used by the shader splitter. Only reserve against the
//! available input, as the requested size can come from an unverified header.
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use serde_json::Value;

// A match can read its own output. After each copy, the whole run so far
// can be used as the source for the next one.
pub(crate) fn repeat(out: &mut Vec<u8>, distance: usize, mut count: usize) {
    debug_assert!((1..=out.len()).contains(&distance));
    let start = out.len() - distance;
    out.reserve(count);
    while count != 0 {
        let take = count.min(out.len() - start);
        out.extend_from_within(start..start + take);
        count -= take;
    }
}

// aPLib interleaves literals and offset bytes with MSB-first tag bytes.
struct Tags<'a> {
    bytes: std::iter::Copied<std::slice::Iter<'a, u8>>,
    tag: u8,
    mask: u8,
}

impl Tags<'_> {
    fn bit(&mut self) -> Result<bool> {
        if self.mask == 0 {
            self.tag = self.bytes.next().context("truncated aPLib bitstream")?;
            self.mask = 0x80;
        }
        let set = self.tag & self.mask != 0;
        self.mask >>= 1;
        Ok(set)
    }

    fn gamma(&mut self) -> Result<usize> {
        let mut value = 1;
        loop {
            value = (value << 1) | usize::from(self.bit()?);
            ensure!(value <= 0x1000000, "overflow in aPLib gamma code");
            if !self.bit()? {
                return Ok(value);
            }
        }
    }

    fn long_match(
        &mut self,
        after_match: bool,
        previous: usize,
        written: usize,
    ) -> Result<(usize, usize)> {
        let high = self.gamma()?;
        if !after_match && high == 2 {
            let length = self.gamma()?;
            ensure!(
                (1..=written).contains(&previous),
                "aPLib repeat offset {previous} invalid at output {written}"
            );
            return Ok((previous, length));
        }
        let high = high - if after_match { 2 } else { 3 };
        let low = self.bytes.next().context("truncated aPLib match offset")?;
        let distance = (high << 8) | usize::from(low);
        let length = self.gamma()?
            + match distance {
                128..1280 => 0,
                1280..32000 => 1,
                _ => 2,
            };
        ensure!(
            (1..=written).contains(&distance),
            "aPLib offset {distance} invalid at output {written}"
        );
        Ok((distance, length))
    }
}

fn aplib(src: &[u8], limit: usize) -> Result<Vec<u8>> {
    const TOO_LARGE: &str = "aPLib block exceeds expected size";
    ensure!(!src.is_empty() && limit != 0, "empty aPLib block");
    let mut out = Vec::with_capacity(src.len().min(limit));
    out.push(src[0]);
    let mut stream = Tags {
        bytes: src[1..].iter().copied(),
        tag: 0,
        mask: 0,
    };
    let mut previous = 0;
    let mut after_match = false;
    loop {
        let written = out.len();
        if !stream.bit()? {
            let byte = stream.bytes.next().context("truncated aPLib literal")?;
            ensure!(written < limit, TOO_LARGE);
            out.push(byte);
            after_match = false;
            continue;
        }
        let (distance, length) = if !stream.bit()? {
            stream.long_match(after_match, previous, written)?
        } else if !stream.bit()? {
            let byte = stream.bytes.next().context("truncated aPLib short match")?;
            let distance = usize::from(byte >> 1);
            if distance == 0 {
                return Ok(out);
            }
            ensure!(
                distance <= written,
                "aPLib short offset {distance} exceeds output {written}"
            );
            (distance, 2 + usize::from(byte & 1))
        } else {
            let mut distance = 0;
            for _ in 0..4 {
                distance = (distance << 1) | usize::from(stream.bit()?);
            }
            ensure!(written < limit, TOO_LARGE);
            ensure!(
                distance <= written,
                "aPLib 4-bit offset {distance} exceeds output {written}"
            );
            out.push(if distance == 0 {
                0
            } else {
                out[written - distance]
            });
            after_match = false;
            continue;
        };
        ensure!(length <= limit - written, TOO_LARGE);
        repeat(&mut out, distance, length);
        previous = distance;
        after_match = true;
    }
}

// Retro asks for a prefix, which can end in the middle of a match.
pub(crate) fn retro(src: &[u8], n: usize) -> Option<Vec<u8>> {
    let mut input = src.iter().copied();
    let mut out = Vec::with_capacity(n.min(src.len()));
    while out.len() < n {
        let flags = input.next()?;
        for bit in (0..8).rev() {
            let byte = input.next()?;
            if flags & (1 << bit) == 0 {
                out.push(byte);
            } else {
                let distance = (usize::from(byte & 15) << 8) | usize::from(input.next()?);
                if distance == 0 || distance > out.len() {
                    return None;
                }
                let count = (usize::from(byte >> 4) + 3).min(n - out.len());
                repeat(&mut out, distance, count);
            }
            if out.len() == n {
                break;
            }
        }
    }
    Some(out)
}

// CryEngine reads flags low bit first. Unwritten ring slots are spaces.
// Finish the last match so the caller can report the exact decoded size.
fn cry(src: &[u8], n: usize) -> Vec<u8> {
    let mut ring = [b' '; 4096];
    let mut write = 4078;
    let mut input = src.iter().copied();
    let mut out = Vec::with_capacity(n.min(src.len()));
    'stream: while let Some(flags) = input.next() {
        for bit in 0..8 {
            if out.len() >= n {
                break 'stream;
            }
            let Some(byte) = input.next() else {
                break 'stream;
            };
            if flags & (1 << bit) != 0 {
                out.push(byte);
                ring[write] = byte;
                write = (write + 1) & 4095;
            } else {
                let Some(second) = input.next() else {
                    break 'stream;
                };
                let pos = usize::from(byte) | (usize::from(second & 0xf0) << 4);
                for offset in 0..usize::from(second & 15) + 3 {
                    let value = ring[(pos + offset) & 4095];
                    out.push(value);
                    ring[write] = value;
                    write = (write + 1) & 4095;
                }
            }
        }
    }
    out
}

// Haxe uses '%' and ':' for digits 62 and 63, and omits padding. Return
// the first invalid byte as metadata to preserve the Python KeyError.
fn haxe(data: &[u8]) -> Result<(Value, Vec<u8>)> {
    const TABLE: [u8; 256] = {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789%:";
        let mut table = [u8::MAX; 256];
        let mut i = 0;
        while i < alphabet.len() {
            table[alphabet[i] as usize] = i as u8;
            i += 1;
        }
        table
    };
    let mut out = Vec::with_capacity(data.len() - data.len().div_ceil(4));
    for group in data.chunks(4) {
        ensure!(group.len() != 1, "truncated Haxe base64 payload");
        let mut digits = [0; 4];
        for (digit, &byte) in digits.iter_mut().zip(group) {
            *digit = TABLE[usize::from(byte)];
            if *digit == u8::MAX {
                return Ok((byte.into(), Vec::new()));
            }
        }
        let [a, b, c, d] = digits;
        let decoded = [(a << 2) | (b >> 4), (b << 4) | (c >> 2), (c << 6) | d];
        out.extend_from_slice(&decoded[..group.len() - 1]);
    }
    Ok((Value::Null, out))
}

fn word(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(*data.get(at..)?.first_chunk()?) as usize)
}

// Append at most the remaining output budget. A complete stream returns its
// compressed length, so each container can enforce its own padding rules.
pub(crate) fn inflate(
    src: &[u8],
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<Option<usize>, flate2::DecompressError> {
    inflate_with(Decompress::new(true), src, out, limit)
}

pub(crate) fn inflate_with(
    mut decoder: Decompress,
    src: &[u8],
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<Option<usize>, flate2::DecompressError> {
    let mut buffer = [0; 16384];
    while out.len() < limit {
        let before = decoder.total_in() as usize;
        let written = decoder.total_out();
        let space = buffer.len().min(limit - out.len());
        let status =
            decoder.decompress(&src[before..], &mut buffer[..space], FlushDecompress::None)?;
        let count = (decoder.total_out() - written) as usize;
        out.extend_from_slice(&buffer[..count]);
        let consumed = decoder.total_in() as usize;
        if status == Status::StreamEnd {
            return Ok(Some(consumed));
        }
        if consumed == before && count == 0 {
            break;
        }
    }
    Ok(None)
}

// Koei Tecmo's table gives the distance to the next aligned chunk.
// Compressed chunks have a separate length word. Like zlib.decompress,
// this variant accepts padding after the first complete zlib stream.
fn kt(data: &[u8]) -> Result<Option<Vec<u8>>> {
    if data.len() < 16 {
        return Ok(None);
    }
    let chunk = word(data, 0).unwrap();
    let count = word(data, 4).unwrap();
    let total = word(data, 8).unwrap();
    let table_end = 12 + 4 * count;
    if chunk < 0x10000
        || !chunk.is_power_of_two()
        || count == 0
        || count != total.div_ceil(chunk)
        || table_end > data.len()
    {
        return Ok(None);
    }
    let mut at = table_end.next_multiple_of(128);
    let mut out = Vec::new();
    for i in 0..count {
        let stored = word(data, 12 + 4 * i).unwrap();
        let end = at + stored;
        if end > data.len() {
            return Ok(None);
        }
        if stored == chunk.min(total - i * chunk) {
            out.extend_from_slice(&data[at..end]);
        } else {
            let Some(size) = word(data, at) else {
                bail!(
                    "unpack_from requires a buffer of at least {} bytes for unpacking 4 bytes at offset {at} (actual buffer size is {})",
                    at + 4,
                    data.len()
                );
            };
            let raw = &data[at + 4..data.len().min(at + 4 + size)];
            if !matches!(inflate(raw, &mut out, usize::MAX), Ok(Some(_))) {
                return Ok(None);
            }
        }
        at = end.next_multiple_of(128);
    }
    Ok(Some(out))
}

// Gust and KTGL each require a sequence of exact zlib streams followed
// by a single zero length. A stream can legitimately yield no bytes.
fn gust(mut data: &[u8], has_size: bool) -> Option<Vec<u8>> {
    let expected = if has_size {
        let size = word(data, 0)?;
        data = &data[4..];
        Some(size)
    } else {
        None
    };
    let limit = expected.map_or(usize::MAX, |n| n + 1);
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let size = word(data, at)?;
        if size == 0 {
            return (at != 0 && at + 4 == data.len() && expected.is_none_or(|n| n == out.len()))
                .then_some(out);
        }
        at += 4;
        let chunk = data.get(at..at + size)?;
        if chunk[0] != 0x78 || inflate(chunk, &mut out, limit).ok()? != Some(size) {
            return None;
        }
        at += size;
    }
}

// CPython includes the zlib status code and the decoder's diagnostic.
// zlib-rs reports the same stream errors, including invalid distances.
pub(crate) fn zlib_error(error: &flate2::DecompressError) -> String {
    if error.needs_dictionary().is_some() {
        return "Error 2 while decompressing data".to_owned();
    }
    match error.message() {
        Some(message) => format!("Error -3 while decompressing data: {message}"),
        None => "Error -3 while decompressing data".to_owned(),
    }
}

// The public decoder uses signed CPython lengths, even for an archive
// field that can store a full unsigned 64-bit value.
const LENGTH_OVERFLOW: &str = "Python int too large to convert to C ssize_t";

// Reading a single byte past the declared size catches long streams without
// allocating according to an untrusted size.
fn exact(data: &[u8], size: usize, apf: bool) -> Result<(Value, Vec<u8>)> {
    let mut out = Vec::new();
    let budget = size.saturating_add(1);
    ensure!(budget <= isize::MAX as usize, LENGTH_OVERFLOW);
    let consumed = inflate(data, &mut out, budget)
        .map_err(|error| anyhow::anyhow!("invalid zlib stream ({})", zlib_error(&error)))?;
    if consumed != Some(data.len()) || out.len() != size {
        if apf {
            bail!("{:#x} bytes decoded, the entry says {size:#x}", out.len());
        }
        bail!("zlib stream does not match its stored and decoded lengths");
    }
    Ok((Value::Null, out))
}

fn apf(data: &[u8], size: usize, plain: bool) -> Result<(Value, Vec<u8>)> {
    let stored = data.len();
    if plain {
        ensure!(
            stored == size,
            "{stored:#x} stored bytes, the entry says {size:#x}"
        );
        // The adapter can return the original object intact.
        return Ok((Value::Null, Vec::new()));
    }
    // A 258-byte deflate match can use as few as two bits.
    ensure!(
        size <= stored.saturating_mul(1032),
        "{size:#x} bytes from {stored:#x} stored is more than a zlib stream can hold (1032 to 1)"
    );
    exact(data, size, true)
}

// Team Ninja's .lnk chunks align relative to the member. A prefix request
// may stop in a chunk and deliberately skips validation of its remainder.
fn lnk(data: &[u8], size: usize, fields: &Value) -> Result<(Value, Vec<u8>)> {
    let offset = fields["offset"].as_u64().context("Missing lnk offset")? as usize;
    let stored = fields["stored"]
        .as_u64()
        .context("Missing lnk stored length")? as usize;
    let limit = fields["limit"].as_f64().map(|n| n as usize);
    let want = limit.map_or(size, |n| size.min(n));
    let mut out = Vec::new();
    let mut rel = 0;
    while rel + 4 <= stored && out.len() < want {
        let at = offset + rel;
        let header = word(data, at).with_context(|| {
            format!(
                "0x4 bytes at {at:#x} lie outside the {:#x} bytes there are",
                data.len()
            )
        })?;
        ensure!(
            (1..=0xffff).contains(&header),
            "invalid lnk chunk header {header:#x}"
        );
        rel += 4;
        let start = at + 4;
        let count = header & 0x7fff;
        let end = data.len().min(start + count);
        let chunk = &data[start..end];
        if header & 0x8000 != 0 {
            ensure!(
                count > 0 && rel + count <= stored,
                "invalid lnk compressed chunk size {count:#x}"
            );
            let budget = if limit.is_some() {
                want
            } else {
                size.saturating_add(1)
            };
            ensure!(budget - out.len() <= isize::MAX as usize, LENGTH_OVERFLOW);
            let consumed = inflate(chunk, &mut out, budget).map_err(|error| {
                anyhow::anyhow!("invalid lnk zlib chunk: {}", zlib_error(&error))
            })?;
            ensure!(
                limit.is_some() || consumed == Some(chunk.len()),
                "incomplete or trailing data in lnk zlib chunk"
            );
        } else {
            ensure!(
                rel + count <= stored,
                "invalid lnk raw chunk size {count:#x}"
            );
            out.extend_from_slice(chunk);
        }
        rel = (rel + count).next_multiple_of(16);
    }
    if limit.is_some() {
        out.truncate(want);
    } else {
        ensure!(
            out.len() == size,
            "invalid lnk inflated size ({:#x} != {size:#x})",
            out.len()
        );
    }
    Ok((Value::Null, out))
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    // Saturate a negative or oversized prefix length. A Retro length
    // includes the header in addition to its 64-bit payload size.
    let size = || {
        fields["n"]
            .as_u64()
            .map(|n| n as usize)
            .or_else(|| fields["n"].as_f64().map(|n| n as usize))
            .context("Missing shader decode size")
    };
    let out = match fields["codec"].as_str() {
        Some("haxe") => return haxe(data),
        Some("aplib") => Some(aplib(data, size()?)?),
        Some("cry") => Some(cry(data, size()?)),
        Some("retro") => retro(data, size()?),
        Some("exact") => return exact(data, size()?, false),
        Some("apf") => return apf(data, size()?, fields["plain"] == true),
        Some("lnk") => return lnk(data, size()?, fields),
        Some("kt") => kt(data)?,
        Some("gust") => gust(data, false),
        Some("ktgl") => gust(data, true),
        _ => bail!("Unknown shader block codec"),
    };
    Ok(match out {
        Some(bytes) => (Value::Null, bytes),
        None => (Value::Bool(false), Vec::new()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aplib_short_matches_overlap_and_respect_the_budget() -> Result<()> {
        let block = b"A\xd8\x03\0";
        assert_eq!(aplib(block, 4)?, b"AAAA");
        assert_eq!(
            aplib(block, 3).unwrap_err().to_string(),
            "aPLib block exceeds expected size"
        );
        assert_eq!(aplib(b"A\xe1\x80\0", 2)?, b"A\0");
        assert_eq!(
            aplib(b"A\xbf\xff\xff\xff\xff\xff\xff", 32)
                .unwrap_err()
                .to_string(),
            "overflow in aPLib gamma code"
        );
        Ok(())
    }

    #[test]
    fn lzss_prefix_and_ring_have_different_stop_rules() {
        assert_eq!(retro(b"\x40A\xf0\x01", 4).unwrap(), b"AAAA");
        assert_eq!(retro(b"\x80\0\0", 4), None);
        assert_eq!(cry(b"\x01A\xee\xff", 4), [b'A'; 19]);
        assert_eq!(cry(b"\x05A\0\x01B", 6), b"A    B");
    }

    #[test]
    fn haxe_unpadded_and_invalid_bytes() -> Result<()> {
        assert_eq!(haxe(b"%:::Zg")?.1, b"\xfb\xff\xfff");
        assert_eq!(haxe(b"A=")?.0, Value::from(b'='));
        assert_eq!(
            haxe(b"?").unwrap_err().to_string(),
            "truncated Haxe base64 payload"
        );
        Ok(())
    }

    #[test]
    fn strict_zlib_checks_both_lengths() -> Result<()> {
        let empty = b"\x78\x9c\x03\x00\x00\x00\x00\x01";
        assert!(exact(empty, 0, false)?.1.is_empty());
        assert!(exact(empty, 1, false).is_err());
        assert!(exact(&empty[..7], 0, false).is_err());
        assert!(exact(&empty.repeat(2), 0, false).is_err());
        assert!(apf(empty, 1032 * empty.len() + 1, false).is_err());
        Ok(())
    }
}
