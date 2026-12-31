//! Bounded decoders for individual NUP extents. Each worker has its own
//! cursor, buffers and frame history. Workers never seek a shared descriptor.
use anyhow::{Context, Result, bail, ensure};
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufReader, Read, Write},
    os::unix::fs::FileExt,
};

pub struct Extent<'a> {
    pub file: &'a File,
    pub at: u64,
    pub stored: u64,
    pub size: u64,
    pub codec: u8,
    pub digest: [u8; 32],
}
struct View<'a> {
    file: &'a File,
    pos: u64,
    end: u64,
}
impl Read for View<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let limit = b.len().min((self.end - self.pos) as usize);
        if limit == 0 {
            return Ok(0);
        }
        let n = self.file.read_at(&mut b[..limit], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}
impl Extent<'_> {
    fn view(&self) -> Result<View<'_>> {
        Ok(View {
            file: self.file,
            pos: self.at,
            end: self
                .at
                .checked_add(self.stored)
                .context("Extent overflow")?,
        })
    }

    fn zstd<'a, 'b>(
        &self,
        mut reader: impl Read + 'a,
        frame: &'b mut FrameDecoder,
    ) -> Result<StreamingDecoder<impl Read + 'a, &'b mut FrameDecoder>> {
        // ruzstd reports zero for both an absent and an explicit zero size.
        // Inspect the descriptor, then replay the same bytes to the decoder.
        let mut header = [0; 5];
        reader.read_exact(&mut header)?;
        let descriptor = header[4];
        ensure!(descriptor & 0x08 == 0, "Reserved Zstandard frame flag");
        let bytes = io::Cursor::new(header).chain(reader);
        let decoder = StreamingDecoder::new_with_decoder(bytes, frame)?;
        // A single-segment frame always declares its size. Other frames
        // carry the field only when the high two bits are nonzero.
        ensure!(
            descriptor & 0xe0 == 0 || decoder.decoder.content_size() == self.size,
            "Zstandard frame size differs from NUP file size"
        );
        Ok(decoder)
    }
}
struct Checked<'a, W> {
    writer: &'a mut W,
    hash: Sha256,
    left: u64,
}
impl<W: Write> Checked<'_, W> {
    fn put(&mut self, data: &[u8]) -> Result<()> {
        self.left = self
            .left
            .checked_sub(data.len() as u64)
            .context("Excess decompressed bytes")?;
        self.hash.update(data);
        self.writer.write_all(data)?;
        Ok(())
    }
    fn pump(&mut self, mut r: impl Read, buf: &mut [u8]) -> Result<()> {
        loop {
            let n = r.read(buf)?;
            if n == 0 {
                return Ok(());
            }
            self.put(&buf[..n])?;
        }
    }
}
pub struct Worker {
    raw: Vec<u8>,
    compressed: Vec<u8>,
    zstd: FrameDecoder,
}
impl Worker {
    pub fn new() -> Self {
        let mut zstd = FrameDecoder::new();
        zstd.set_max_window_size(128 << 20);
        Self {
            raw: vec![0; 512 << 10],
            compressed: vec![0; 65536],
            zstd,
        }
    }
    pub fn copy(&mut self, x: &Extent<'_>, writer: &mut impl Write) -> Result<()> {
        let mut out = Checked {
            writer,
            hash: Sha256::new(),
            left: x.size,
        };
        match x.codec {
            0 => out.pump(x.view()?, &mut self.raw)?,
            1 => {
                let mut reader = BufReader::with_capacity(64 << 10, x.view()?);
                let mut decoder = x.zstd(&mut reader, &mut self.zstd)?;
                out.pump(&mut decoder, &mut self.raw)?;
                let frame = decoder.into_frame_decoder();
                ensure!(
                    frame.is_finished()
                        && reader.buffer().is_empty()
                        && reader.get_ref().pos == reader.get_ref().end,
                    "Incomplete or trailing Zstandard data"
                );
                if let Some(sum) = frame.get_checksum_from_data() {
                    ensure!(
                        Some(sum) == frame.get_calculated_checksum(),
                        "Corrupt Zstandard frame checksum"
                    );
                }
            }
            2 => self.lz4(x, None, |plain| out.put(plain))?,
            _ => bail!("Unknown package codec"),
        }
        ensure!(
            out.left == 0 && out.hash.finalize()[..] == x.digest,
            "File failed its NUP length or SHA-256 check"
        );
        Ok(())
    }
    // Classification only. Full-file authentication is deferred to copy().
    pub fn prefix(&mut self, x: &Extent<'_>, buf: &mut [u8; 32]) -> Result<usize> {
        let n = x.size.min(32);
        self.write_prefix(x, n, &mut &mut buf[..])?;
        Ok(n as usize)
    }
    // Write at most the requested number of bytes, without allocating
    // according to the declared size or reading later LZ4B payloads.
    pub fn write_prefix(&mut self, x: &Extent<'_>, n: u64, writer: &mut impl Write) -> Result<()> {
        let n = n.min(x.size);
        if n == 0 {
            return Ok(());
        }
        let copied = match x.codec {
            0 => io::copy(&mut x.view()?.take(n), writer)?,
            1 => {
                let decoder = x.zstd(
                    BufReader::with_capacity(64 << 10, x.view()?),
                    &mut self.zstd,
                )?;
                io::copy(&mut decoder.take(n), writer)?
            }
            2 => return self.lz4(x, Some(n), |bytes| Ok(writer.write_all(bytes)?)),
            _ => bail!("Unknown package codec"),
        };
        ensure!(copied == n, "Truncated NUP member");
        Ok(())
    }
    fn lz4(
        &mut self,
        x: &Extent<'_>,
        prefix: Option<u64>,
        mut consume: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut table = BufReader::with_capacity(8192, x.view()?);
        let mut h = [0; 16];
        table.read_exact(&mut h).context("truncated LZ4B header")?;
        let shift = u32::from_le_bytes(h[4..8].try_into()?);
        let count = u32::from_le_bytes(h[8..12].try_into()?) as u64;
        ensure!(
            &h[..4] == b"LZ4B" && (12..=16).contains(&shift) && h[12..] == [0; 4],
            "invalid LZ4B header"
        );
        let block = 1_u64 << shift;
        let start = 16 + 8 * (count + 1);
        ensure!(count == x.size.div_ceil(block), "invalid LZ4B block count");
        ensure!(start <= x.stored, "truncated LZ4B offset table");
        let mut bytes = [0; 8];
        table.read_exact(&mut bytes)?;
        let mut pos = u64::from_le_bytes(bytes);
        ensure!(pos == start, "invalid LZ4B extent bounds");
        // Even a short prefix requires the table to span the declared extent.
        if prefix.is_some() {
            x.file.read_exact_at(&mut bytes, x.at + start - 8)?;
            ensure!(
                u64::from_le_bytes(bytes) == x.stored,
                "Invalid last LZ4B offset"
            );
        }
        let mut payload = x.view()?;
        payload.pos += start;
        let mut payload =
            BufReader::with_capacity(if prefix.is_some() { 0 } else { 128 << 10 }, payload);
        let mut wanted = prefix.unwrap_or(x.size);
        for i in 0..count {
            table.read_exact(&mut bytes)?;
            let end = u64::from_le_bytes(bytes);
            ensure!(
                i + 1 != count || end == x.stored,
                "invalid LZ4B extent bounds"
            );
            let n = end.saturating_sub(pos);
            let size = block.min(x.size - i * block);
            ensure!(
                n > 0 && n <= size && end <= x.stored,
                "invalid LZ4B block {i} bounds"
            );
            let input = &mut self.compressed[..n as usize];
            payload.read_exact(input)?;
            let take = size.min(wanted);
            if n == size {
                consume(&input[..take as usize])?
            } else {
                let plain = &mut self.raw[..size as usize];
                ensure!(
                    lz4_flex::block::decompress_into(input, plain)
                        .with_context(|| format!("Invalid LZ4 block {i}"))?
                        == plain.len(),
                    "Short LZ4 block {i}"
                );
                consume(&plain[..take as usize])?;
            }
            wanted -= take;
            if prefix.is_some() && wanted == 0 {
                return Ok(());
            }
            pos = end;
        }
        ensure!(wanted == 0, "Incomplete LZ4B data");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom};

    #[test]
    fn zstd_header_must_agree_with_extent() -> Result<()> {
        let mut worker = Worker::new();
        let data = [b'a'; 64];
        for (header, valid) in [
            (&[0x20, 64][..], true),
            (&[0, 0], true),     // explicit window, absent size
            (&[0x30, 64], true), // unused bit, not reserved
            (&[0x28, 64], false),
            (&[0x20, 65], false),
            (&[0x80, 0, 0, 0, 0, 0], false), // explicit zero
            (&[0x80, 0, 64, 0, 0, 0], true),
        ] {
            let mut bytes = vec![0x28, 0xb5, 0x2f, 0xfd];
            bytes.extend(header);
            bytes.extend([1, 2, 0]); // final raw block, 64 bytes
            bytes.extend(data);
            let mut file = tempfile::tempfile()?;
            file.write_all(&bytes)?;
            let extent = Extent {
                file: &file,
                at: 0,
                stored: bytes.len() as u64,
                size: data.len() as u64,
                codec: 1,
                digest: Sha256::digest(data).into(),
            };
            // Force a short first read in the middle of the frame magic.
            let split = bytes[..2].chain(&bytes[2..]);
            assert_eq!(extent.zstd(split, &mut worker.zstd).is_ok(), valid);
            let mut out = Vec::new();
            assert_eq!(worker.copy(&extent, &mut out).is_ok(), valid, "{header:?}");
            assert_eq!(
                worker.prefix(&extent, &mut [0; 32]).is_ok(),
                valid,
                "{header:?}"
            );
            if valid {
                assert_eq!(out, data);
            } else {
                assert!(out.is_empty());
            }
        }
        Ok(())
    }
    fn lz4b(plain: &[u8]) -> Vec<u8> {
        let n = plain.len().div_ceil(4096);
        let mut v = b"LZ4B".to_vec();
        v.extend(12u32.to_le_bytes());
        v.extend((n as u32).to_le_bytes());
        v.extend([0; 4]);
        let mut stored = Vec::new();
        let mut pos = 24 + 8 * n;
        v.extend((pos as u64).to_le_bytes());
        for (k, src) in plain.chunks(4096).enumerate() {
            let encoded = lz4_flex::block::compress(src);
            let part = if k % 2 == 0 && encoded.len() < src.len() {
                encoded.as_slice()
            } else {
                src
            };
            stored.extend_from_slice(part);
            pos += part.len();
            v.extend((pos as u64).to_le_bytes());
        }
        v.extend(stored);
        v
    }
    #[test]
    fn compressed_extent_checks() -> Result<()> {
        let mut file = tempfile::tempfile()?;
        let mut worker = Worker::new();
        for i in 0..200usize {
            let data: Vec<_> = (0..(256 + i * 101)).map(|k| (k % 53) as u8).collect();
            let mut zstd = vec![0x28, 0xb5, 0x2f, 0xfd, 0x60];
            zstd.extend(((data.len() - 256) as u16).to_le_bytes());
            zstd.extend(&((data.len() as u32 * 8 + 1).to_le_bytes())[..3]);
            zstd.extend(&data);
            for (codec, bytes) in [(0, data.clone()), (1, zstd), (2, lz4b(&data))] {
                file.seek(SeekFrom::Start(37))?;
                file.write_all(&bytes)?;
                file.write_all(&[0])?;
                let mut x = Extent {
                    file: &file,
                    at: 37,
                    stored: bytes.len() as u64,
                    size: data.len() as u64,
                    codec,
                    digest: Sha256::digest(&data).into(),
                };
                let mut output = vec![];
                let mut buf = [0; 32];
                assert_eq!(worker.prefix(&x, &mut buf)?, 32);
                assert_eq!(buf, data[..32]);
                for limit in [0, 4095, 4096, 4097, i * 73, data.len() + 1] {
                    let mut head = vec![];
                    worker.write_prefix(&x, limit as u64, &mut head)?;
                    assert_eq!(head, data[..limit.min(data.len())]);
                }
                worker.copy(&x, &mut output)?;
                assert_eq!(output, data);
                x.stored -= 1;
                assert!(worker.copy(&x, &mut io::sink()).is_err());
                x.stored += 2;
                if codec == 2 {
                    assert!(worker.prefix(&x, &mut buf).is_err());
                }
                assert!(worker.copy(&x, &mut io::sink()).is_err());
                x.stored -= 1;
                x.digest[0] ^= 1;
                assert!(worker.copy(&x, &mut io::sink()).is_err());
            }
        }
        Ok(())
    }
}
