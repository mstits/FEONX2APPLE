//! Snowdrop BERG slices and WEST directories, plus Needle shaders inside
//! PACx archives. These formats share the same raw LZ4 block decoder and
//! the common shader validators. Only RT metadata needs the Python parser.
use crate::split_binary::{CTL, Sections, nvn2, pointer, span, stage, word};
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use memchr::memmem;
use ruzstd::decoding::{FrameDecoder, StreamingDecoder, errors::ExecuteSequencesError};
use serde_json::{Value, json};
use std::io::{ErrorKind, Read};

const HEADER: usize = 20;
const BLOCK: usize = 1 << 16;
const ZSTD: &[u8; 4] = b"\x28\xb5\x2f\xfd";
const LZ4: &[u8; 4] = b"\x91\xd9\xcd\xbb";
const NVN2: &[u8; 4] = b"\xef\x02\xbc\xda";
const INDEX: &str = "index out of range";

fn record(head: &[u8]) -> bool {
    matches!(head, [0xc5 | 0xc6, 0, 0xcd, 0xab]) || head == NVN2
}

fn byte(data: &[u8], pos: &mut usize) -> Result<usize> {
    let b = *data.get(*pos).context(INDEX)?;
    *pos += 1;
    Ok(b as usize)
}

fn sequence(data: &[u8], pos: &mut usize, mut len: usize) -> Result<usize> {
    if len == 15 {
        loop {
            let extra = byte(data, pos)?;
            len += extra;
            if extra < 255 {
                break;
            }
        }
    }
    Ok(len)
}

// The stream has no compressed extents. Each block ends with a literal run
// and starts with an empty history, even if appended to a previous block.
fn lz4_block(
    data: &[u8],
    mut pos: usize,
    size: usize,
    prefix: bool,
    raw: &mut Vec<u8>,
) -> Result<usize> {
    let base = raw.len();
    let end = base.checked_add(size).context("invalid block size")?;
    loop {
        let token = byte(data, &mut pos)?;
        let len = sequence(data, &mut pos, token >> 4)?;
        let remaining = end - raw.len();
        ensure!(
            len <= data.len() - pos && (len <= remaining || prefix),
            "literal run exceeds the block"
        );
        raw.extend_from_slice(&data[pos..pos + len.min(remaining)]);
        pos += len;
        if raw.len() == end {
            return Ok(pos);
        }

        let distance = byte(data, &mut pos)? | (byte(data, &mut pos)? << 8);
        ensure!(
            distance != 0 && distance <= raw.len() - base,
            "invalid match distance"
        );
        let len = sequence(data, &mut pos, token & 15)? + 4;
        let remaining = end - raw.len();
        ensure!(len < remaining || prefix, "block ends in a match");
        // Overlapping matches can repeat a short pattern many times.
        let start = raw.len() - distance;
        let stop = raw.len() + len.min(remaining);
        while raw.len() < stop {
            let count = (raw.len() - start).min(stop - raw.len());
            raw.extend_from_within(start..start + count);
        }
        if raw.len() == end {
            return Ok(pos);
        }
    }
}

fn zlib_error(error: flate2::DecompressError) -> anyhow::Error {
    if error.needs_dictionary().is_some() {
        anyhow::anyhow!("Error 2 while decompressing data")
    } else if let Some(message) = error.message() {
        anyhow::anyhow!("Error -3 while decompressing data: {message}")
    } else {
        error.into()
    }
}

fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = Decompress::new(true);
    let mut raw = Vec::new();
    loop {
        let at = decoder.total_in() as usize;
        let before = raw.len();
        raw.reserve(8192);
        let status = decoder
            .decompress_vec(&data[at..], &mut raw, FlushDecompress::None)
            .map_err(zlib_error)?;
        if status == Status::StreamEnd {
            return Ok(raw);
        }
        ensure!(
            raw.len() > before || decoder.total_in() as usize > at,
            "Error -5 while decompressing data: incomplete or truncated stream"
        );
    }
}

// ruzstd retains the rolling window until it can discard the oldest
// bytes. On a failed frame that can hide a complete first block. Probe
// that block alone to distinguish a truncated cache from a false magic.
fn cache_prefix(block: &[u8]) -> bool {
    if block.len() < 3 {
        return false;
    }
    match block[0] & 6 {
        0 => {
            let len = u32::from_le_bytes([block[0], block[1], block[2], 0]) >> 3;
            len >= HEADER as u32 && block.len() >= 3 + HEADER && record(&block[3..7])
        }
        4 => {
            // Single compressed block, standard 128 KiB window, no checksum.
            let header = [0x28, 0xb5, 0x2f, 0xfd, 0, 0x38, block[0] | 1];
            let mut head = [0; HEADER];
            StreamingDecoder::new(header.as_slice().chain(&block[1..]))
                .is_ok_and(|mut frame| frame.read_exact(&mut head).is_ok() && record(&head[..4]))
        }
        _ => false,
    }
}

const ZSTD_EOF: &str = "Compressed data ended before the end-of-stream marker was reached";

fn frame_error(error: impl Into<anyhow::Error>, wrapped: bool) -> anyhow::Error {
    for err in error.into().chain() {
        if err
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == ErrorKind::UnexpectedEof)
        {
            return anyhow::anyhow!(if wrapped { "truncated frame" } else { ZSTD_EOF });
        }
        if matches!(
            err.downcast_ref::<ExecuteSequencesError>(),
            Some(ExecuteSequencesError::TooManyBytesGenerated { .. })
        ) {
            return anyhow::anyhow!(
                "Unable to decompress Zstandard data: Destination buffer is too small"
            );
        }
    }
    anyhow::anyhow!("Unable to decompress Zstandard data: Data corruption detected")
}

fn finish_frame(
    mut decoder: StreamingDecoder<&[u8], &mut FrameDecoder>,
    raw: &mut Vec<u8>,
    base: usize,
    descriptor: u8,
) -> Result<usize> {
    let wrapped = raw.len() != base;
    decoder
        .read_to_end(raw)
        .map_err(|e| frame_error(e, wrapped))?;
    let (tail, frame) = decoder.into_parts();
    ensure!(frame.is_finished(), "truncated frame");
    ensure!(
        descriptor & 0xe0 == 0 || frame.content_size() == (raw.len() - base) as u64,
        "Unable to decompress Zstandard data: Data corruption detected"
    );
    if let Some(sum) = frame.get_checksum_from_data() {
        ensure!(
            Some(sum) == frame.get_calculated_checksum(),
            "Unable to decompress Zstandard data: Restored data doesn't match checksum"
        );
    }
    Ok(tail.len())
}

fn zstd(mut data: &[u8], frame: &mut FrameDecoder) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    while !data.is_empty() {
        // A stored member can be a sequence of independent frames with
        // skippable metadata frames between them.
        if data.len() >= 4 && word(data, 0) & !15 == 0x184d2a50 {
            ensure!(data.len() >= 8, ZSTD_EOF);
            data = data.get(8 + word(data, 4)..).context(ZSTD_EOF)?;
            continue;
        }
        ensure!(
            data.starts_with(ZSTD) || ZSTD.starts_with(data),
            "Unable to decompress Zstandard data: Unknown frame descriptor"
        );
        let descriptor = *data.get(4).context(ZSTD_EOF)?;
        ensure!(
            descriptor & 8 == 0,
            "Unable to decompress Zstandard data: Unsupported frame parameter"
        );
        let decoder = StreamingDecoder::new_with_decoder(data, &mut *frame)
            .map_err(|e| frame_error(e, false))?;
        let base = raw.len();
        let left = finish_frame(decoder, &mut raw, base, descriptor)?;
        data = &data[data.len() - left..];
    }
    Ok(raw)
}

struct Chunk {
    start: usize,
    end: usize,
    bytes: Vec<u8>,
}

// Probe only the first decoded header. A frame magic can occur in arbitrary
// data, and a valid frame can contain an unrelated asset.
fn wrapped(data: &[u8], label: &str) -> Result<Vec<Chunk>> {
    let mut chunks = Vec::new();
    let mut frame = FrameDecoder::new();
    for start in memmem::find_iter(data, ZSTD) {
        if data
            .get(start + 4)
            .is_none_or(|descriptor| descriptor & 8 != 0)
        {
            continue;
        }
        let Ok(mut decoder) = StreamingDecoder::new_with_decoder(&data[start..], &mut frame) else {
            continue;
        };
        let mut head = [0; HEADER];
        let first = *decoder.get_ref();
        if let Err(e) = decoder.read_exact(&mut head) {
            if cache_prefix(first) {
                return Err(frame_error(e, true))
                    .with_context(|| format!("{label} Snowdrop chunk @{start:#x}"));
            }
            continue;
        }
        if !record(&head[..4]) {
            continue;
        }
        let mut bytes = head.to_vec();
        let left = finish_frame(decoder, &mut bytes, 0, data[start + 4])
            .with_context(|| format!("{label} Snowdrop chunk @{start:#x}"))?;
        chunks.push(Chunk {
            start,
            end: data.len() - left,
            bytes,
        });
    }
    Ok(chunks)
}

#[derive(Default)]
struct Output {
    rows: Vec<Value>,
    bytes: Vec<u8>,
}

impl Output {
    fn objects(&mut self, raw: &[u8], label: &str) {
        for at in memmem::find_iter(raw, CTL) {
            let d = &raw[at..];
            let (ctl, code, min_ctl, min_code) = if nvn2(d) {
                (word(d, 0x30), word(d, 0x44), 0x48, 1)
            } else if d.len() >= 0x708 {
                (word(d, 0x20), word(d, 0x704), 0x760, 0x34)
            } else {
                continue;
            };
            if ctl < min_ctl || ctl & 3 != 0 || code < min_code || ctl + code > d.len() {
                continue;
            }
            let Some(st) = stage(&d[..ctl], &d[ctl..ctl + code], true) else {
                continue;
            };
            // The control's own fields give both section lengths here.
            self.rows.push(json!([label, at, st, ctl, code]));
            self.bytes.extend_from_slice(&d[..ctl + code]);
        }
    }

    fn lz4(&mut self, data: &[u8], label: &str) -> Result<()> {
        let mut end = 8;
        let mut raw = Vec::new();
        for magic in memmem::find_iter(data, LZ4) {
            if magic <= end {
                continue;
            }
            let start = magic - 1;
            if !(4..15).contains(&(data[start] >> 4)) {
                continue;
            }
            raw.clear();
            if lz4_block(data, start, HEADER, true, &mut raw).is_err()
                || word(&raw, 8) != 0
                || word(&raw, 16) != 0
                || word(&raw, 12) < 0x760
            {
                continue;
            }
            let name = format!("{label}#SNOWDROP@{start:#x}");
            let size = HEADER + word(&raw, 12);
            ensure!(
                size <= 16 << 20 && size <= (data.len() - start).saturating_mul(255),
                "{name}: invalid LZ4 cache length {size}"
            );
            raw.clear();
            end = start;
            while raw.len() < size {
                let count = BLOCK.min(size - raw.len());
                end = lz4_block(data, end, count, false, &mut raw)
                    .with_context(|| format!("{name}: incomplete LZ4 cache block at {end:#x}"))?;
            }
            self.objects(&raw, &name);
        }
        Ok(())
    }

    fn bare_zlib(&mut self, data: &[u8], label: &str) -> Result<()> {
        let mut decoder = Decompress::new(true);
        let mut raw = Vec::new();
        let mut end = 0;
        let mut next = 0;
        for (start, pair) in data.windows(2).enumerate() {
            if pair[0] & 0x8f != 8
                || pair[1] & 32 != 0
                || start < next
                || !u16::from_be_bytes([pair[0], pair[1]]).is_multiple_of(31)
            {
                continue;
            }
            next = start + 2;
            if start < end || start + 26 > data.len() {
                continue;
            }
            decoder.reset(true);
            let mut head = [0; HEADER];
            let peek = &data[start..data.len().min(start + 256)];
            if decoder
                .decompress(peek, &mut head, FlushDecompress::None)
                .is_err()
                || decoder.total_out() != HEADER as u64
                || !head.starts_with(b"\xd4\x00\xcd\xab")
                || word(&head, 8) != 0
                || word(&head, 12) != word(&head, 16)
            {
                continue;
            }
            let total = word(&head, 12) + HEADER;
            raw.clear();
            end = start;
            while raw.len() < total {
                let size = BLOCK.min(total - raw.len());
                let stop = data.len().min(end + size + 0x500);
                let base = raw.len();
                raw.resize(base + size + 1, 0);
                decoder.reset(true);
                let status = decoder
                    .decompress(&data[end..stop], &mut raw[base..], FlushDecompress::None)
                    .map_err(zlib_error)
                    .with_context(|| {
                        format!("{label} Snowdrop zlib record @{start:#x}, block @{end:#x}")
                    })?;
                ensure!(
                    decoder.total_out() == size as u64 && status == Status::StreamEnd,
                    "{label} Snowdrop zlib record @{start:#x}: block @{end:#x} did not finish at {size} raw bytes"
                );
                raw.truncate(base + size);
                end += decoder.total_in() as usize;
            }
            self.objects(&raw, &format!("{label}#SDFZLIB@{start:#x}"));
        }
        Ok(())
    }

    fn decode(
        &mut self,
        data: &[u8],
        context: &str,
        name: &str,
        frame: &mut FrameDecoder,
    ) -> Result<()> {
        ensure!(
            data.len() >= HEADER,
            "{context}: truncated Snowdrop cache header"
        );
        let size = word(data, 12);
        let stored = word(data, 16);
        ensure!(
            stored > 0 && HEADER + stored <= data.len(),
            "{context}: stored bytes out of bounds"
        );
        let body = &data[HEADER..HEADER + stored];
        let raw = if data[0] == 0xc6 {
            zstd(body, frame).context("zstd")?
        } else {
            inflate(body).context("zlib")?
        };
        ensure!(
            raw.len() == size,
            "{context}: expected {size} raw bytes, got {}",
            raw.len()
        );
        self.objects(&raw, name);
        Ok(())
    }

    fn records(&mut self, data: &[u8], label: &str, chunks: &[Chunk]) -> Result<()> {
        let mut ci = 0;
        let mut frame = FrameDecoder::new();
        for start in memchr::memchr3_iter(0xc5, 0xc6, 0xef, data) {
            if start + HEADER + 4 > data.len() || !record(&data[start..start + 4]) {
                continue;
            }
            while ci < chunks.len() && start >= chunks[ci].end {
                ci += 1;
            }
            if ci < chunks.len() && start >= chunks[ci].start {
                continue;
            }
            let body = &data[start + HEADER..];
            if data[start] == 0xc6 {
                if !body.starts_with(ZSTD) {
                    continue;
                }
            } else if body[0] & 15 != 8
                || !u16::from_be_bytes([body[0], body[1]]).is_multiple_of(31)
            {
                continue;
            }
            self.decode(
                &data[start..],
                &format!("{label} Snowdrop record @{start:#x}"),
                &format!("{label}#SNOWDROP@{start:#x}"),
                &mut frame,
            )?;
        }
        Ok(())
    }

    fn scan(&mut self, data: &[u8], label: &str) -> Result<()> {
        let chunks = wrapped(data, label)?;
        self.bare_zlib(data, label)?;
        if data.starts_with(b"BERG\x17\0\0\0") {
            self.lz4(data, label)?;
        }
        self.records(data, label, &chunks)?;
        for chunk in chunks {
            self.records(
                &chunk.bytes,
                &format!("{label}#SDFZSTD@{:#x}", chunk.start),
                &[],
            )?;
        }
        Ok(())
    }
}

// WEST leaf fields use variable-width little-endian integers. The high
// nibble of the size descriptor counts additional bytes after the length.
struct Leaf<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Leaf<'a> {
    fn take(&mut self, count: usize) -> &'a [u8] {
        let start = self.pos;
        self.pos += count;
        &self.data[start.min(self.data.len())..self.pos.min(self.data.len())]
    }

    fn fixed(&mut self, count: usize) -> Result<&'a [u8]> {
        ensure!(
            self.pos + count <= self.data.len(),
            "unpack_from requires a buffer of at least {} bytes for unpacking {count} bytes at offset {} (actual buffer size is {})",
            self.pos + count,
            self.pos,
            self.data.len()
        );
        Ok(self.take(count))
    }

    fn byte(&mut self) -> Result<usize> {
        byte(self.data, &mut self.pos)
    }

    fn number(&mut self, count: usize) -> Result<usize> {
        let bytes = self.take(count);
        let mut buf = [0; 8];
        let width = bytes.len().min(buf.len());
        buf[..width].copy_from_slice(&bytes[..width]);
        ensure!(
            bytes[width..].iter().all(|&x| x == 0),
            "Snowdrop WEST extent is too large"
        );
        Ok(u64::from_le_bytes(buf) as usize)
    }

    fn parse(&mut self, tag: u8, prefix: &mut String, rows: &mut Vec<Value>) -> Result<()> {
        let suffix = tag > b'K';
        let count = tag - if suffix { b'L' } else { b'A' };
        if count != 0 {
            self.take(4);
            let extra = self.byte()? & 3;
            if extra != 0 {
                self.take(extra + 8);
            }
        }
        let mut parts = Vec::new();
        for _ in 0..count {
            let flags = self.byte()?;
            let raw = self.number((flags & 3) + 1)?;
            let (kind, stored) = if flags & 0x20 != 0 {
                let kind = self.byte()?;
                let lengths = self.byte()?;
                let stored = self.number(lengths & 15)?;
                self.take(lengths >> 4);
                (kind, stored)
            } else {
                (0, raw)
            };
            let offset = self.number((flags >> 2) & 7)?;
            let package = u16::from_le_bytes(self.fixed(2)?.try_into()?);
            let mut blocks = Vec::new();
            if kind != 0 && flags & 0x40 == 0 && raw > BLOCK {
                for pair in self.fixed(raw.div_ceil(BLOCK) * 2)?.as_chunks::<2>().0 {
                    blocks.push(u16::from_le_bytes(*pair));
                }
            }
            parts.push((package, offset, raw, stored, kind, blocks));
        }
        if suffix {
            let len = self.byte()?;
            prefix.extend(self.take(len).iter().copied().map(char::from));
        }
        if prefix.ends_with(".mcache") {
            for (package, offset, raw, stored, kind, blocks) in parts {
                rows.push(json!([package, offset, raw, stored, kind, blocks, prefix]));
            }
        }
        Ok(())
    }
}

fn toc(data: &[u8], label: &str) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    if data.len() < 0x60 || !data.starts_with(b"WEST") || word(data, 4) < 43 {
        return Ok(rows);
    }
    let version = word(data, 4);
    let raw_size = word(data, 8);
    let stored = word(data, 12);
    let end = data.len() - 0x30;
    ensure!(
        end >= 0x60 + stored
            && data[end..].starts_with(b"massive\0")
            && data.ends_with(b"ubisoft\0"),
        "{label}: unexpected Snowdrop WEST v{version} TOC layout"
    );
    let tree = inflate(&data[end - stored..end])
        .with_context(|| format!("{label}: corrupt Snowdrop WEST TOC stream"))?;
    ensure!(
        tree.len() == raw_size,
        "{label}: Snowdrop WEST TOC length {} != {raw_size}",
        tree.len()
    );

    // A depth-first visit reuses the prefix across sibling branches. Every
    // node occupies at least one byte, so bound visits even for cyclic input.
    let mut pending = vec![(0, 0)];
    let mut prefix = String::new();
    let mut visits = 0;
    while let Some((at, len)) = pending.pop() {
        let Some(&tag) = tree.get(at) else { continue };
        visits += 1;
        ensure!(visits <= tree.len(), "{label}: cyclic Snowdrop WEST TOC");
        prefix.truncate(len);
        let mut cursor = Leaf {
            data: &tree,
            pos: at + 1,
        };
        match tag {
            0 => {}
            1..=31 => {
                prefix.extend(cursor.take(tag as usize).iter().copied().map(char::from));
                pending.push((cursor.pos, prefix.len()));
            }
            b'A'..=b'Z' => cursor.parse(tag, &mut prefix, &mut rows)?,
            _ => {
                pending.push((word(cursor.fixed(4)?, 0), len));
                pending.push((cursor.pos, len));
            }
        }
    }
    Ok(rows)
}

// Needle descriptors can have a padded control span. Keep the declared
// control bytes, skipping padding, and validate both spans inside this
// container before returning offsets into the unchanged input.
fn needle(data: &[u8], label: &str, offsets: &Value) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut visit = |start: usize| -> Result<()> {
        if data.len().saturating_sub(start) < 12 {
            return Ok(());
        }
        let size = u32::from_be_bytes(data[start + 8..start + 12].try_into()?) as usize;
        if size < 0x98 + 0x48 || size > data.len() - start {
            return Ok(());
        }
        let end = start + size;
        let mut pos = start + 12;
        let source = format!("{label} NEEDLE @{start:#x}");
        while let Some(rel) = memmem::find(&data[pos..end], CTL) {
            let ctl = pos + rel;
            let ampere = nvn2(&data[ctl..end]);
            let (desc, min, own) = if ampere {
                (0x98, 0x48, 0x30)
            } else {
                (0x90, 0x760, 0x20)
            };
            if size < desc + min {
                break;
            }
            ensure!(
                ctl >= start + 12 + desc && ctl + min <= end,
                "{source}: incomplete NVN section at {ctl:#x}"
            );
            let at = ctl - desc;
            let offset = word(data, at + 0x30);
            let code = word(data, at + 0x34);
            let nk = word(data, at + 0x38);
            let stored = word(data, at + 0x3c);
            let nc = word(data, ctl + own);
            ensure!(
                offset == desc && (min..=stored).contains(&nc) && (!ampere || nc == stored),
                "{source}: invalid control offset or control length at {at:#x}"
            );
            ensure!(
                code >= offset + stored && nk != 0 && code + nk <= end - at,
                "{source}: NVN section at {at:#x} is outside its HNSHV002 container"
            );
            let code = at + code;
            let loc = format!("{source}: NVN section at {at:#x}");
            let st = stage(&data[ctl..ctl + nc], &data[code..code + nk], true)
                .with_context(|| format!("{loc}: unknown shader stage"))?;
            Sections { ctl, nc, code, nk }.check(data, st, &loc)?;
            rows.push(json!([start, at, st, ctl, nc, code, nk]));
            pos = code + nk;
        }
        Ok(())
    };
    if let Some(offsets) = offsets.as_array() {
        for entry in offsets {
            visit(entry.as_u64().context("Invalid Needle offset")? as usize)?;
        }
    } else {
        for start in memmem::find_iter(data, b"HNSHV002") {
            visit(start)?;
        }
    }
    Ok(rows)
}

// PACx 402 can itself be a plain root. Recognize a chunked wrapper only
// when both lengths match the complete table. 403 and 405 additionally
// carry a dependency table preceding that chunk table.
type PacChunks = Vec<(usize, usize)>;
type PacRoot = (usize, usize, usize, PacChunks);

fn pac_pairs(data: &[u8]) -> PacChunks {
    data.as_chunks::<8>()
        .0
        .iter()
        .map(|pair| (word(pair, 0), word(pair, 4)))
        .collect()
}

fn pac_outer(data: &[u8]) -> Option<PacRoot> {
    if data.len() < 0x2c || !data.starts_with(b"PACx402L") || word(data, 12) != data.len() {
        return None;
    }
    let offset = word(data, 16);
    let stored = word(data, 20);
    let raw = word(data, 24);
    let count = word(data, 32);
    if !(1..=0x10000).contains(&count)
        || 0x24 + 8 * count > offset
        || offset + stored > data.len()
        || stored == 0
        || raw < 0x30
    {
        return None;
    }
    let chunks = pac_pairs(&data[0x24..0x24 + 8 * count]);
    if chunks.iter().any(|(c, u)| c > u)
        || chunks.iter().map(|p| p.0).sum::<usize>() != stored
        || chunks.iter().map(|p| p.1).sum::<usize>() != raw
    {
        return None;
    }
    Some((offset, stored, raw, chunks))
}

fn pac_unpack(
    data: &[u8],
    mut pos: usize,
    chunks: &[(usize, usize)],
    size: usize,
    label: &str,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for &(stored, raw) in chunks {
        span(data, pos as u128, stored, label)?;
        let input = &data[pos..pos + stored];
        if stored == raw {
            bytes.extend_from_slice(input);
        } else {
            ensure!(
                raw <= stored.saturating_mul(255),
                "{label}: invalid LZ4 chunk at {pos:#x}: an LZ4 block of {stored} bytes that would expand to {raw} (exceeds 255 to 1)"
            );
            let used = lz4_block(input, 0, raw, false, &mut bytes)
                .with_context(|| format!("{label}: invalid LZ4 chunk at {pos:#x}"))?;
            ensure!(
                used == stored,
                "{label}: invalid LZ4 chunk at {pos:#x}: trailing bytes"
            );
        }
        pos += stored;
    }
    ensure!(
        bytes.len() == size,
        "{label}: its chunks give {:#x} bytes, its length is {size:#x}",
        bytes.len()
    );
    Ok(bytes)
}

fn pac_header(data: &[u8], source: &str) -> Result<PacRoot> {
    span(data, 0x10, 24, &format!("{source} header"))?;
    let (offset, stored, size) = (word(data, 16), word(data, 20), word(data, 24));
    let table = 0x30 + word(data, 0x20);
    let length = word(data, 0x24);
    let table_label = format!("{source} root chunk table");
    span(data, table as u128, 4, &table_label)?;
    let count = word(data, table);
    ensure!(
        count > 0 && 4 + 8 * count <= length,
        "{source} root chunk count {count} in a table of {length:#x} bytes"
    );
    span(data, (table + 4) as u128, 8 * count, &table_label)?;
    let chunks = pac_pairs(&data[table + 4..table + 4 + 8 * count]);
    ensure!(
        chunks.iter().map(|p| p.0).sum::<usize>() == stored,
        "{source} root chunks do not add up to its stored length {stored:#x}"
    );
    Ok((offset, stored, size, chunks))
}

fn pac_parts(data: &[u8], label: &str) -> Result<Output> {
    let (version, magic) = match data.get(..8) {
        Some(b"PACx402L") => (402, b"PACx402L"),
        Some(b"PACx403L") => (403, b"PACx402L"),
        Some(b"PACx405L") => (405, b"\0\0\0\x00405L"),
        _ => bail!("Invalid PACx magic"),
    };
    let source = format!("{label}: PACx {version}");
    let root_version = if version == 405 { 405 } else { 402 };
    let (offset, _, size, chunks) = if version == 402 {
        pac_outer(data).context("Invalid PACx magic")?
    } else {
        pac_header(data, &source)?
    };
    let root = pac_unpack(data, offset, &chunks, size, &format!("{source} root"))?;
    ensure!(
        root.starts_with(magic),
        "{source} root is not a PACx {root_version} archive"
    );
    if memmem::find(&root, b"Shader").is_none() {
        return Ok(Output::default());
    }
    span(
        &root,
        16,
        8,
        &format!("{label}: PACx {root_version} root header"),
    )?;
    let trees = word(&root, 16);
    let info = word(&root, 20);
    let mut out = Output {
        rows: vec![json!(["root", root.len()])],
        bytes: root,
    };
    if info == 0 {
        return Ok(out);
    }
    let header = span(
        &out.bytes,
        (0x30 + trees) as u128,
        16,
        &format!("{source} block table"),
    )?;
    let count = pointer(&out.bytes, header);
    let table = pointer(&out.bytes, header + 8);
    let length = count * 32;
    ensure!(
        table + length <= size as u128,
        "{source} block entries: {length:#x} bytes at {table:#x} lie outside the {size:#x} bytes there are"
    );
    let offsets = (0..count as usize).map(|i| table as usize + 32 * i);
    let expected = 16
        + offsets
            .clone()
            .map(|at| 32 + 8 * word(&out.bytes, at + 20))
            .sum::<usize>();
    ensure!(
        expected == info,
        "{source} block table is not {info:#x} bytes"
    );
    for (i, at) in offsets.enumerate() {
        // Pointers always address the root, never an already decoded block.
        let root = &out.bytes[..size];
        let name = pointer(root, at) as usize;
        let stored = word(root, at + 8);
        let raw = word(root, at + 12);
        let pos = word(root, at + 16);
        let n = word(root, at + 20);
        let entries = pointer(root, at + 24);
        let name = if name > 0 && name < size {
            let end = memchr::memchr(0, &root[name..]).map_or(size - 1, |x| name + x);
            String::from_utf8_lossy(&root[name..end]).into_owned()
        } else {
            i.to_string()
        };
        let path = format!("{label}/{name}");
        let mut chunks = Vec::new();
        for j in 0..n {
            let p = span(
                root,
                entries + 8 * j as u128,
                8,
                &format!("{path}: chunk {j}"),
            )?;
            chunks.push((word(root, p), word(root, p + 4)));
        }
        ensure!(
            chunks.iter().map(|p| p.0).sum::<usize>() == stored,
            "{path}: the chunks do not add up to the block's stored length {stored:#x}"
        );
        let block = pac_unpack(data, pos, &chunks, raw, &path)?;
        out.rows.push(json!([name, raw]));
        out.bytes.extend_from_slice(&block);
    }
    Ok(out)
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let op = fields["op"]
        .as_str()
        .context("Missing Snowdrop operation")?;
    let label = fields["label"].as_str().unwrap_or_default();
    let number = |key: &str| -> Result<usize> {
        Ok(fields[key].as_u64().context("Invalid Snowdrop integer")? as usize)
    };
    let mut out = Output::default();
    match op {
        "sequence" => {
            let mut pos = number("pos")?;
            let len = sequence(data, &mut pos, number("n")?)?;
            return Ok((json!([len, pos]), Vec::new()));
        }
        "block" => {
            let end = lz4_block(
                data,
                number("pos")?,
                number("size")?,
                fields["prefix"] == true,
                &mut out.bytes,
            )?;
            return Ok((json!(end), out.bytes));
        }
        "wrapped" => {
            for chunk in wrapped(data, label)? {
                out.rows
                    .push(json!([chunk.start, chunk.end, chunk.bytes.len()]));
                out.bytes.extend_from_slice(&chunk.bytes);
            }
        }
        "objects" => out.objects(data, label),
        "toc" => out.rows = toc(data, label)?,
        "indexed" if data.starts_with(NVN2) => {
            out.decode(data, label, label, &mut FrameDecoder::new())?
        }
        "indexed" | "records" => out.records(data, label, &[])?,
        "zlib" => out.bare_zlib(data, label)?,
        "lz4" => out.lz4(data, label)?,
        "scan" => out.scan(data, label)?,
        "needle" => out.rows = needle(data, label, &fields["offsets"])?,
        "outer" => return Ok((json!(pac_outer(data)), Vec::new())),
        "parts" => out = pac_parts(data, label)?,
        "unpack" => {
            let chunks: PacChunks = serde_json::from_value(fields["chunks"].clone())?;
            out.bytes = pac_unpack(data, number("at")?, &chunks, number("size")?, label)?;
        }
        _ => bail!("Unknown Snowdrop operation {op}"),
    }
    Ok((Value::Array(out.rows), out.bytes))
}
