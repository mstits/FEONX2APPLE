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
                let mut decoder = StreamingDecoder::new_with_decoder(
                    BufReader::with_capacity(64 << 10, x.view()?),
                    &mut self.zstd,
                )?;
                out.pump(&mut decoder, &mut self.raw)?;
                let (reader, frame) = decoder.into_parts();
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
            2 => self.lz4(x, false, |plain| out.put(plain))?,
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
        let n = x.size.min(32) as usize;
        if n == 0 {
            return Ok(0);
        }
        match x.codec {
            0 => x.view()?.read_exact(&mut buf[..n])?,
            1 => StreamingDecoder::new_with_decoder(
                BufReader::with_capacity(64 << 10, x.view()?),
                &mut self.zstd,
            )?
            .read_exact(&mut buf[..n])?,
            2 => self.lz4(x, true, |plain| {
                buf[..n].copy_from_slice(&plain[..n]);
                Ok(())
            })?,
            _ => bail!("Unknown package codec"),
        }
        Ok(n)
    }
    fn lz4(
        &mut self,
        x: &Extent<'_>,
        prefix: bool,
        mut consume: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut table = BufReader::with_capacity(8192, x.view()?);
        let mut h = [0; 16];
        table.read_exact(&mut h)?;
        let shift = u32::from_le_bytes(h[4..8].try_into()?);
        let count = u32::from_le_bytes(h[8..12].try_into()?) as u64;
        ensure!(
            &h[..4] == b"LZ4B" && (12..=16).contains(&shift) && h[12..] == [0; 4],
            "Invalid LZ4B header"
        );
        let block = 1_u64 << shift;
        let start = 16 + 8 * (count + 1);
        ensure!(
            count == x.size.div_ceil(block) && start <= x.stored,
            "Invalid LZ4B table"
        );
        let mut bytes = [0; 8];
        table.read_exact(&mut bytes)?;
        let mut pos = u64::from_le_bytes(bytes);
        ensure!(pos == start, "Invalid first LZ4B offset");
        if prefix {
            // A survey stops after one block. Still require the complete
            // offset table to describe precisely the declared extent.
            x.file.read_exact_at(&mut bytes, x.at + start - 8)?;
            ensure!(
                u64::from_le_bytes(bytes) == x.stored,
                "Invalid last LZ4B offset"
            );
        }
        let mut payload = x.view()?;
        payload.pos += start;
        let mut payload = BufReader::with_capacity(if prefix { 0 } else { 128 << 10 }, payload);
        for i in 0..count {
            table.read_exact(&mut bytes)?;
            let end = u64::from_le_bytes(bytes);
            let n = end.checked_sub(pos).context("Reversed LZ4B offsets")?;
            let size = block.min(x.size - i * block);
            ensure!(n > 0 && n <= size && end <= x.stored, "Invalid LZ4B block");
            let input = &mut self.compressed[..n as usize];
            payload.read_exact(input)?;
            if n == size {
                consume(input)?
            } else {
                let plain = &mut self.raw[..size as usize];
                ensure!(
                    lz4_flex::block::decompress_into(input, plain)? == plain.len(),
                    "Short LZ4B block"
                );
                consume(plain)?;
            }
            if prefix {
                return Ok(());
            }
            pos = end;
        }
        ensure!(pos == x.stored, "Trailing LZ4B bytes");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom};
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
