//! Retro Studios material forms and GFPAK archive tables, adapted from
//! nxnative shader_split.py (MIT). Pass the selected resources back to
//! the shared SNVN and game-specific decompression callbacks in order.
use crate::split_aplib::{inflate, retro, zlib_error};
use crate::split_binary::{pointer, word};
use crate::split_mt::unpack;
use crate::split_rdhs::decode_zstd;
use anyhow::{Context, Result, bail, ensure};
use memchr::memmem;
use ruzstd::decoding::FrameDecoder;
use serde_json::{Value, json};
use std::fmt::Write;

fn number(d: &[u8], at: usize, little: bool) -> usize {
    let bytes = d[at..at + 8].try_into().unwrap();
    if little {
        u64::from_le_bytes(bytes) as usize
    } else {
        u64::from_be_bytes(bytes) as usize
    }
}

fn order(d: &[u8], at: usize) -> bool {
    number(d, at, true) < number(d, at, false)
}

fn hex(data: &[u8]) -> String {
    let mut result = String::with_capacity(data.len() * 2);
    for b in data {
        write!(result, "{b:02x}").unwrap();
    }
    result
}

#[derive(Default)]
struct Batch {
    rows: Vec<Value>,
    raw: Vec<u8>,
}

impl Batch {
    fn full(&self) -> bool {
        self.rows.len() >= 4096 || self.raw.len() >= 8 << 20
    }

    fn zlib(&mut self, input: &[u8]) -> Result<()> {
        let consumed = inflate(input, &mut self.raw, usize::MAX)
            .map_err(|e| anyhow::anyhow!("zlib: {}", zlib_error(&e)))?;
        ensure!(
            consumed.is_some(),
            "zlib: Error -5 while decompressing data: incomplete or truncated stream"
        );
        Ok(())
    }

    fn forms(&mut self, d: &[u8], label: &str, start: usize) -> Result<Option<usize>> {
        let tail = d.get(start..).context("Invalid Retro resource cursor")?;
        for rel in memmem::find_iter(tail, b"RFRM") {
            let at = start + rel;
            if at < 5 || d[at - 5..at - 1] != [1, 0, 0, 0] {
                continue;
            }
            let src = &d[at - 1..];
            let Some(head) = retro(src, 32) else { continue };
            if !head.starts_with(b"RFRM") || &head[20..24] != b"MTRL" {
                continue;
            }
            let size = number(&head, 4, order(&head, 4));
            let Some(len) = size.checked_add(32) else {
                continue;
            };
            let Some(data) = retro(src, len) else {
                continue;
            };
            self.rows.push(json!([
                format!("{label}@{:#x}", at - 5),
                self.raw.len(),
                len,
                1,
                null
            ]));
            self.raw.extend_from_slice(&data);
            if self.full() {
                return Ok(Some(at + 4));
            }
        }
        Ok(None)
    }

    fn pack(&mut self, d: &[u8], label: &str, start: usize) -> Result<Option<usize>> {
        let a = d
            .get(32..)
            .and_then(|tail| memmem::find(tail, b"ADIR"))
            .with_context(|| format!("{label}: RFRM PACK without an ADIR chunk"))?
            + 32;
        unpack(d, (a + 4) as u128, 8)?;
        let little = order(d, a + 4);
        let length = number(d, a + 4, little);
        unpack(d, (a + 24) as u128, 4)?;
        let count = if little {
            word(d, a + 24)
        } else {
            u32::from_be_bytes(d[a + 24..a + 28].try_into().unwrap()) as usize
        };
        let bytes = length.saturating_sub(4);
        let stride = bytes.checked_div(count).unwrap_or(36);
        if length < 4 || !matches!(stride, 36 | 52 | 60) || count * stride != bytes {
            let shown = if length < 4 {
                format!("-{:#x}", 4 - length)
            } else {
                format!("{bytes:#x}")
            };
            bail!(
                "{label}: ADIR of {count} entries in {shown} bytes, neither 36, 52 nor 60 bytes each"
            );
        }
        let mut frame = FrameDecoder::new();
        // A truncated directory has no further MTRL tags to inspect.
        let available = d.len().saturating_sub(a + 28).div_ceil(stride);
        for i in start..count.min(available) {
            let e = a + 28 + stride * i;
            if !d[e..].starts_with(b"MTRL") {
                continue;
            }
            let header = e + if stride == 36 { 20 } else { 28 };
            unpack(d, header as u128, 16)?;
            let off = number(d, header, little);
            let len = number(d, header + 8, little);
            let stored = if stride == 36 {
                len
            } else {
                number(d, unpack(d, (e + 44) as u128, 8)?, little)
            };
            let id = hex(&d[e + 4..e + 20]);
            ensure!(
                stored == len,
                "{label}: MTRL resource {id} is stored compressed ({stored:#x} of {len:#x} bytes), which this reader does not decode"
            );
            let tail = d.get(off..).unwrap_or_default();
            let item = &tail[..len.min(tail.len())];
            ensure!(
                item.starts_with(b"RFRM"),
                "{label}: MTRL resource {id} is not an RFRM form"
            );
            let body = item.get(32..).unwrap_or_default();
            let begin = self.raw.len();
            if body.first() == Some(&0x78) {
                self.zlib(body)?;
            } else if body.starts_with(b"\x28\xb5\x2f\xfd") {
                decode_zstd(body, &mut self.raw, &mut frame, usize::MAX)
                    .map_err(|e| anyhow::anyhow!("zstd: {e}"))?;
            } else {
                self.rows
                    .push(json!([format!("{label}/{id}"), off, item.len(), 0, null]));
                if self.full() {
                    return Ok(Some(i + 1));
                }
                continue;
            }
            self.rows.push(json!([
                format!("{label}/{id}"),
                begin,
                self.raw.len() - begin,
                1,
                null
            ]));
            if self.full() {
                return Ok(Some(i + 1));
            }
        }
        Ok(None)
    }

    fn gfpak(&mut self, d: &[u8], label: &str, start: usize) -> Result<Option<usize>> {
        let version = d.get(8..).unwrap_or_default();
        ensure!(
            version.starts_with(&[0, 16, 0, 0]),
            "{label}: GFPAK version {}, not 0x1000",
            hex(&version[..version.len().min(4)])
        );
        unpack(d, 16, 16)?;
        let files = pointer(d, 24);
        for i in start..word(d, 16) {
            let e = unpack(d, files + 24 * i as u128, 24)?;
            let codec = u16::from_le_bytes([d[e + 2], d[e + 3]]);
            let size = word(d, e + 4);
            let off = pointer(d, e + 16).min(d.len() as u128) as usize;
            let stored = word(d, e + 8).min(d.len() - off);
            let (offset, len) = match codec {
                0 | 2 | 3 => (off, stored),
                1 => {
                    let begin = self.raw.len();
                    self.zlib(&d[off..off + stored])?;
                    (begin, self.raw.len() - begin)
                }
                _ => bail!(
                    "{label}: entry {i} has compression {codec}, which this reader does not decode"
                ),
            };
            self.rows
                .push(json!([format!("#{i}"), offset, len, codec, size]));
            if self.full() {
                return Ok(Some(i + 1));
            }
        }
        Ok(None)
    }
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing resource label")?;
    let start = fields["start"].as_u64().unwrap_or(0) as usize;
    let mut batch = Batch::default();
    let result = match fields["mode"].as_str() {
        Some("forms") => batch.forms(d, label, start),
        Some("pack") => batch.pack(d, label, start),
        Some("gfpak") => batch.gfpak(d, label, start),
        _ => bail!("Unknown resource reader"),
    };
    let (next, error) = match result {
        Ok(next) => (next, None),
        Err(error) => (None, Some(error.to_string())),
    };
    let rows = Value::Array(vec![Value::Array(batch.rows), json!(next), json!(error)]);
    Ok((rows, batch.raw))
}
