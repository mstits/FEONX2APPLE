//! MonoGame XNB's XMemCompress variant of LZX. XNB frames reset the bit
//! reader, but the window, repeat offsets, code lengths and current LZX
//! block all survive the boundary.
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

const WINDOW: usize = 1 << 16;
const VERBATIM: usize = 1;
const ALIGNED: usize = 2;
const RAW: usize = 3;
const INDEX_ERROR: &str = "index out of range";

/// Little-endian words, consumed most significant bit first. Like the
/// pinned decoder, allow a word of zero lookahead at a frame boundary.
struct Bits<'a> {
    src: &'a [u8],
    at: usize,
    value: usize,
    left: usize,
}

impl Bits<'_> {
    fn ensure(&mut self, width: usize) {
        while self.left < width {
            let word = self
                .src
                .get(self.at..self.at + 2)
                .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
            self.value = self.value << 16 | usize::from(word);
            self.left += 16;
            self.at += 2;
        }
    }

    fn read(&mut self, width: usize) -> usize {
        self.ensure(width);
        self.left -= width;
        (self.value >> self.left) & ((1 << width) - 1)
    }
}

struct Codes {
    lengths: Vec<u8>,
    symbols: Vec<u16>,
    width: usize,
}

impl Codes {
    fn new(count: usize) -> Self {
        Self {
            lengths: vec![0; count],
            symbols: Vec::new(),
            width: 0,
        }
    }

    /// Canonical codes up to the fast lookup width fill a contiguous
    /// prefix table. Longer codes walk pairs of nodes after that table.
    fn build(&mut self, direct: usize) -> Result<()> {
        self.width = direct.min(usize::from(*self.lengths.iter().max().unwrap_or(&0)));
        let root = 1 << self.width;
        self.symbols.clear();
        self.symbols.resize(root, 0);
        if self.width == 0 {
            return Ok(());
        }
        let mut code = 0;
        for width in 1..=16 {
            // A complete direct table needs no overflow tree.
            if width == self.width + 1 && code == 1 << 16 {
                break;
            }
            let step = 1 << (16 - width);
            for (symbol, &len) in self.lengths.iter().enumerate() {
                if usize::from(len) != width {
                    continue;
                }
                let mut slot = code >> (16 - self.width);
                if width <= self.width {
                    ensure!(code + step <= 1 << 16, "decode table overrun");
                    let end = (code + step) >> (16 - self.width);
                    self.symbols[slot..end].fill(symbol as u16);
                } else {
                    ensure!(code + step <= 1 << 16, "decode table overflow");
                    for depth in self.width..width {
                        if self.symbols[slot] == 0 {
                            // An incomplete tree can exhaust the reference's
                            // allowance of one internal node per symbol.
                            ensure!(
                                self.symbols.len() < root + 2 * self.lengths.len(),
                                "list assignment index out of range"
                            );
                            self.symbols[slot] = (self.symbols.len() / 2) as u16;
                            self.symbols.extend_from_slice(&[0, 0]);
                        }
                        slot = 2 * usize::from(self.symbols[slot]) + ((code >> (15 - depth)) & 1);
                    }
                    self.symbols[slot] = symbol as u16;
                }
                code += step;
            }
        }
        ensure!(code == 1 << 16, "a bad or incomplete huffman table");
        Ok(())
    }

    fn decode(&self, bits: &mut Bits<'_>) -> usize {
        bits.ensure(16);
        let mut shift = bits.left - self.width;
        let prefix = bits.value >> shift;
        let mut symbol = usize::from(self.symbols[prefix & ((1 << self.width) - 1)]);
        while symbol >= self.lengths.len() {
            shift -= 1;
            symbol = usize::from(self.symbols[2 * symbol + ((bits.value >> shift) & 1)]);
        }
        bits.left -= usize::from(self.lengths[symbol]);
        symbol
    }

    /// Each range has its own pretree. Runs can extend beyond the range
    /// into the next one, so preserve any deltas that fit in the alphabet.
    fn read_lengths(
        &mut self,
        bits: &mut Bits<'_>,
        pre: &mut Codes,
        mut at: usize,
        end: usize,
    ) -> Result<()> {
        for n in &mut pre.lengths {
            *n = bits.read(4) as u8;
        }
        pre.build(6)?;
        while at < end {
            let (count, delta) = match pre.decode(bits) {
                17 => (4 + bits.read(4), None),
                18 => (20 + bits.read(5), None),
                19 => (4 + bits.read(1), Some(pre.decode(bits))),
                d => (1, Some(d)),
            };
            let len = if let Some(d) = delta {
                let old = usize::from(self.lengths[at]);
                let next = if old >= d { old } else { old + 17 };
                next.checked_sub(d)
                    .context("byte must be in range(0, 256)")? as u8
            } else {
                0
            };
            let stop = (at + count).min(self.lengths.len());
            self.lengths[at..stop].fill(len);
            at += count;
        }
        Ok(())
    }
}

struct Decoder {
    window: Vec<u8>,
    pos: usize,
    offsets: [usize; 3],
    kind: usize,
    block_size: usize,
    remaining: usize,
    pretree: Codes,
    main: Codes,
    length: Codes,
    aligned: Codes,
    frames: usize,
    intel_size: i64,
    intel_started: bool,
    intel_pos: i64,
}

impl Decoder {
    fn new() -> Self {
        Self {
            window: vec![0; WINDOW],
            pos: 0,
            offsets: [1; 3],
            kind: 0,
            block_size: 0,
            remaining: 0,
            pretree: Codes::new(20),
            main: Codes::new(256 + 50 * 8),
            length: Codes::new(250),
            aligned: Codes::new(8),
            frames: 0,
            intel_size: 0,
            intel_started: false,
            intel_pos: 0,
        }
    }

    fn block(&mut self, bits: &mut Bits<'_>) -> Result<()> {
        if self.kind == RAW {
            bits.at += self.block_size & 1;
            bits.left = 0;
        }
        self.kind = bits.read(3);
        self.block_size = (bits.read(16) << 8) | bits.read(8);
        self.remaining = self.block_size;
        match self.kind {
            VERBATIM | ALIGNED => {
                if self.kind == ALIGNED {
                    for len in &mut self.aligned.lengths {
                        *len = bits.read(3) as u8;
                    }
                    self.aligned.build(7)?;
                }
                self.main.read_lengths(bits, &mut self.pretree, 0, 256)?;
                // A 16-bit window uses 32 position slots.
                self.main
                    .read_lengths(bits, &mut self.pretree, 256, 256 + 32 * 8)?;
                self.main.build(12)?;
                self.intel_started |= self.main.lengths[0xe8] != 0;
                self.length.read_lengths(bits, &mut self.pretree, 0, 249)?;
                self.length.build(12)?;
            }
            RAW => {
                self.intel_started = true;
                bits.ensure(16);
                if bits.left > 16 {
                    bits.at -= 2;
                }
                for offset in &mut self.offsets {
                    *offset = bits
                        .src
                        .get(bits.at..bits.at + 4)
                        .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
                    bits.at += 4;
                }
            }
            other => bail!("block type {other}"),
        }
        Ok(())
    }

    fn offset(&mut self, slot: usize, bits: &mut Bits<'_>) -> usize {
        if slot < 3 {
            self.offsets.swap(0, slot);
            return self.offsets[0];
        }
        let extra = (slot / 2 - 1).min(17);
        let base = if slot < 36 {
            (2 + slot % 2) << extra
        } else {
            (slot - 32) << 17
        };
        let low = if self.kind == ALIGNED && extra >= 3 {
            (bits.read(extra - 3) << 3) + self.aligned.decode(bits)
        } else {
            bits.read(extra)
        };
        let offset = base - 2 + low;
        self.offsets = [offset, self.offsets[0], self.offsets[1]];
        offset
    }

    fn compressed(&mut self, bits: &mut Bits<'_>, end: usize) -> Result<()> {
        while self.pos < end {
            let symbol = self.main.decode(bits);
            if symbol < 256 {
                self.window[self.pos] = symbol as u8;
                self.pos += 1;
                continue;
            }
            let token = symbol - 256;
            let mut count = (token & 7) + 2;
            if count == 9 {
                count += self.length.decode(bits);
            }
            let offset = self.offset(token >> 3, bits);
            let src = self.pos.wrapping_sub(offset) & (WINDOW - 1);
            ensure!(self.pos + count <= WINDOW, "a match overruns the window");
            if offset >= count && src + count <= WINDOW {
                self.window.copy_within(src..src + count, self.pos);
            } else {
                // Overlapping matches can depend on bytes just written.
                for i in 0..count {
                    self.window[self.pos + i] = self.window[(src + i) & (WINDOW - 1)];
                }
            }
            self.pos += count;
        }
        Ok(())
    }

    fn frame(&mut self, src: &[u8], size: usize, out: &mut Vec<u8>) -> Result<()> {
        let mut bits = Bits {
            src,
            at: 0,
            value: 0,
            left: 0,
        };
        if self.frames == 0 && bits.read(1) != 0 {
            self.intel_size = ((bits.read(16) << 16) | bits.read(16)) as i64;
        }
        let mut left = size;
        while left > 0 {
            if self.remaining == 0 {
                self.block(&mut bits)?;
            }
            ensure!(
                bits.at <= src.len() || (bits.at <= src.len() + 2 && bits.left >= 16),
                "the block ended early"
            );
            let count = left.min(self.remaining);
            left -= count;
            self.remaining -= count;
            self.pos &= WINDOW - 1;
            let end = self.pos + count;
            ensure!(end <= WINDOW, "a run straddles the window");
            if self.kind == RAW {
                let raw = src
                    .get(bits.at..bits.at + count)
                    .context("the uncompressed block runs past the block")?;
                self.window[self.pos..end].copy_from_slice(raw);
                self.pos = end;
                bits.at += count;
            } else {
                self.compressed(&mut bits, end)?;
            }
        }
        // Transform only the returned copy. Future matches read the original bytes.
        let start = out.len();
        if let Some(begin) = self.pos.checked_sub(size) {
            out.extend_from_slice(&self.window[begin..self.pos]);
        }
        self.frames += 1;
        if self.frames <= 32768 && self.intel_size != 0 {
            if self.intel_started && size > 10 {
                ensure!(out.len() - start == size, INDEX_ERROR);
                self.transform(&mut out[start..]);
            }
            self.intel_pos += size as i64;
        }
        Ok(())
    }

    fn transform(&self, frame: &mut [u8]) {
        let mut pos = 0;
        while pos < frame.len() - 10 {
            if frame[pos] != 0xe8 {
                pos += 1;
                continue;
            }
            let cur = self.intel_pos + pos as i64;
            let bytes = &mut frame[pos + 1..pos + 5];
            let abs = i64::from(i32::from_le_bytes(bytes[..].try_into().unwrap()));
            if (-cur..self.intel_size).contains(&abs) {
                let rel = if abs >= 0 {
                    abs - cur
                } else {
                    abs + self.intel_size
                };
                bytes.copy_from_slice(&(rel as i32).to_le_bytes());
            }
            pos += 5;
        }
    }
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let first = fields["first_block"].as_bool().unwrap_or(false);
    let header = data.get(6..14).context(INDEX_ERROR)?;
    let end = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    let size = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
    let mut body = data.get(14..end.min(data.len())).unwrap_or_default();
    let mut state = Decoder::new();
    let mut out = Vec::new();
    while out.len() < size {
        let (dst, src) = if body.first() == Some(&0xff) {
            let ([_, a, b, c, d], rest) = body.split_first_chunk().context(INDEX_ERROR)?;
            body = rest;
            (u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*c, *d]))
        } else {
            let (input, rest) = body.split_first_chunk().context(INDEX_ERROR)?;
            body = rest;
            (0x8000, u16::from_be_bytes(*input))
        };
        if dst == 0 || src == 0 {
            break;
        }
        let (frame, rest) = body.split_at(usize::from(src).min(body.len()));
        state.frame(frame, usize::from(dst), &mut out)?;
        body = rest;
        if first {
            break;
        }
    }
    Ok((Value::Null, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stop_after_first_frame_of_raw_block() {
        // Stream header bit zero, raw block of six bytes, repeat offsets.
        let mut data = b"XNBS\x05\x80\0\0\0\0\x06\0\0\0".to_vec();
        data.extend_from_slice(&[0xff, 0, 3, 0, 19, 0, 0x30, 0x60, 0]);
        for offset in [1u32, 2, 3] {
            data.extend_from_slice(&offset.to_le_bytes());
        }
        data.extend_from_slice(b"abc\xff\0\x03\0\x03def");
        let end = (data.len() as u32).to_le_bytes();
        data[6..10].copy_from_slice(&end);
        assert_eq!(run(&data, &json!({"first_block":true})).unwrap().1, b"abc");
        assert_eq!(run(&data, &json!({})).unwrap().1, b"abcdef");
        data.pop();
        assert_eq!(
            run(&data, &Value::Null).unwrap_err().to_string(),
            "the uncompressed block runs past the block"
        );
    }

    #[test]
    fn e8_relocation_uses_the_file_position() {
        let mut decoder = Decoder::new();
        decoder.intel_size = 1024;
        decoder.intel_pos = 100;
        let mut bytes = [0; 21];
        for (at, offset) in [(0, 110_i32), (5, -80), (10, -111), (15, 22)] {
            bytes[at] = 0xe8;
            bytes[at + 1..at + 5].copy_from_slice(&offset.to_le_bytes());
        }
        decoder.transform(&mut bytes);
        for (at, offset) in [(0, 10_i32), (5, 944), (10, -111), (15, 22)] {
            assert_eq!(bytes[at + 1..at + 5], offset.to_le_bytes());
        }
    }
}
