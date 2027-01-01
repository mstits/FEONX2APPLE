//! MonoGame effect containers. Keep the shader bytes in the caller's buffer:
//! v5 carries GLSLC outputs, v8 and v10 separate control and code sections.
use crate::split_binary::CTL;
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use memchr::memmem;
use serde_json::{Value, json};

const GLSLC: &[u8] = b"\x91\x68\x86\x19";
const READER: &[u8] = b".EffectReader";

fn word(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..)?
        .first_chunk()
        .copied()
        .map(u32::from_le_bytes)
}

struct Effect<'a> {
    data: &'a [u8],
    pos: usize,
    version: u8,
    name: String,
}

impl Effect<'_> {
    fn truncated(&self) -> anyhow::Error {
        anyhow::anyhow!(
            "{}: effect is truncated at {:#x} (size {:#x})",
            self.name,
            self.pos,
            self.data.len()
        )
    }

    // A BinaryReader byte advances before a failed read. A failed 32-bit
    // read leaves the cursor unchanged. Raw fields advance even if short.
    fn byte(&mut self) -> Result<u8> {
        let pos = self.pos;
        self.skip(1);
        self.data.get(pos).copied().ok_or_else(|| self.truncated())
    }

    fn skip(&mut self, size: usize) {
        self.pos = self.pos.saturating_add(size);
    }

    fn u32(&mut self) -> Result<u32> {
        let value = word(self.data, self.pos).ok_or_else(|| self.truncated())?;
        self.pos += 4;
        Ok(value)
    }

    fn count(&mut self) -> Result<i32> {
        if self.version == 10 {
            Ok(self.u32()? as i32)
        } else {
            Ok(i32::from(self.byte()?))
        }
    }

    fn string(&mut self) -> Result<()> {
        let mut size = 0usize;
        for shift in (0..).step_by(7) {
            let b = self.byte()?;
            let part = usize::from(b & 127);
            if part != 0 {
                size |= part
                    .checked_shl(shift)
                    .context("Invalid MGFX string length")?;
            }
            if b < 128 {
                self.skip(size);
                break;
            }
        }
        Ok(())
    }

    // MGFX may just be part of another string. Don't claim an effect until
    // the first shader has the expected magic, including on a cut header.
    fn header(&mut self) -> Result<Option<i32>> {
        let buffers = self.count()?;
        if !(0..0x1000).contains(&buffers) {
            return Ok(None);
        }
        for _ in 0..buffers {
            if self.version != 5 {
                self.string()?;
            }
            self.skip(2);
            let bindings = self.count()?;
            if !(0..0x10000).contains(&bindings) {
                return Ok(None);
            }
            self.skip(bindings as usize * if self.version == 10 { 6 } else { 3 });
        }
        let n = self.count()?;
        let first = self.data.get(self.pos..).and_then(|bytes| bytes.get(..13));
        Ok(first.and_then(|bytes| {
            let ok = if self.version == 5 {
                &bytes[5..9] == GLSLC
            } else {
                &bytes[9..13] == CTL
            };
            (ok && (1..0x1000).contains(&n)).then_some(n)
        }))
    }

    fn annotations(&mut self) -> Result<()> {
        ensure!(
            self.count()? == 0,
            "{}: annotations (MonoGame writes none)",
            self.name
        );
        Ok(())
    }

    fn bounded(&mut self, what: &str, limit: i32) -> Result<i32> {
        let n = self.count()?;
        ensure!(
            (0..limit).contains(&n),
            "{}: invalid {what} count {n}",
            self.name
        );
        Ok(n)
    }

    // A parameter's elements and members are themselves parameter lists.
    // Use a work stack so deep structures never recurse on a worker stack.
    fn parameters(&mut self) -> Result<()> {
        let mut lists = vec![Some(self.bounded("parameter", 0x10000)?)];
        while let Some(entries) = lists.pop() {
            let mut left = match entries {
                Some(n) => n,
                None => self.bounded("parameter", 0x10000)?,
            };
            while left > 0 {
                left -= 1;
                self.skip(2);
                let ty = *self
                    .data
                    .get(self.pos - 1)
                    .ok_or_else(|| self.truncated())?;
                self.string()?;
                self.string()?;
                self.annotations()?;
                let rows = usize::from(self.byte()?);
                let cols = usize::from(self.byte()?);
                let elements = self.bounded("parameter", 0x10000)?;
                if elements != 0 {
                    lists.extend([Some(left), None, Some(elements)]);
                    break;
                }
                let members = self.bounded("parameter", 0x10000)?;
                if members != 0 {
                    lists.extend([Some(left), Some(members)]);
                    break;
                }
                match ty {
                    1..=3 => self.skip(4 * rows * cols),
                    4 => self.string()?,
                    _ => (),
                }
            }
        }
        Ok(())
    }

    fn techniques(&mut self, shaders: i32) -> Result<()> {
        let none = if self.version == 10 { -1 } else { 255 };
        for _ in 0..self.bounded("technique", 0x1000)? {
            self.string()?;
            self.annotations()?;
            for _ in 0..self.bounded("pass", 0x1000)? {
                self.string()?;
                self.annotations()?;
                let (v, f) = (self.count()?, self.count()?);
                ensure!(
                    [v, f]
                        .iter()
                        .all(|&i| i == none || (0..shaders).contains(&i)),
                    "{}: a pass names shader {v} / {f} of {shaders}",
                    self.name
                );
                for size in [18, 25, 12] {
                    if self.byte()? != 0 {
                        self.skip(size);
                    }
                }
            }
        }
        if self.version == 10 {
            ensure!(
                self.data
                    .get(self.pos..)
                    .is_some_and(|end| end.starts_with(b"MGFX")),
                "{}: missing trailing MGFX signature at {:#x}",
                self.name,
                self.pos
            );
            self.skip(4);
        }
        Ok(())
    }

    fn read(&mut self, shaders: i32, xnb: bool, rows: &mut Vec<Value>) -> Result<bool> {
        for i in 0..shaders {
            let vs = self.byte()?;
            let size = self.u32()? as usize;
            let start = self.pos;
            let end = start + size;
            let Some(bc) = self.data.get(start..end) else {
                ensure!(
                    !xnb,
                    "{}: shader {i} claims {size:#x} bytes past the end of the file",
                    self.name
                );
                return Ok(false);
            };
            self.pos = end;
            let ctl_end = if self.version == 5 {
                ensure!(
                    vs <= 1 && bc.starts_with(GLSLC) && word(bc, 0x44) == Some(size as u32),
                    "{} shader {i}: {size:#x} bytes, not one GLSLC output of one stage",
                    self.name
                );
                None
            } else {
                let ctl = word(bc, 0).ok_or_else(|| self.truncated())? as usize;
                let code = word(bc, 4 + ctl).map_or(-1, i64::from);
                ensure!(
                    vs <= 1 && 8 + ctl as i64 + code == size as i64,
                    "{} shader {i}: {size:#x} bytes, not a control section and a code area",
                    self.name
                );
                Some(start + 4 + ctl)
            };
            rows.push(json!([vs, start, ctl_end, end]));
            for _ in 0..self.byte()? {
                self.skip(3);
                if self.byte()? != 0 {
                    ensure!(
                        self.version != 5,
                        "{} shader {i}: a sampler state (none in the version 5 effects seen)",
                        self.name
                    );
                    self.skip(20);
                }
                if self.version != 5 {
                    self.string()?;
                }
                self.byte()?;
            }
            let buffers = self.byte()?;
            self.skip(buffers.into());
            if self.version != 5 {
                for _ in 0..self.byte()? {
                    self.string()?;
                    self.skip(4);
                }
            }
        }
        self.parameters()?;
        self.techniques(shaders)?;
        ensure!(
            self.pos <= self.data.len() && (!xnb || self.data[self.pos..].iter().all(|&b| b == 0)),
            "{}: the effect ends at {:#x}, the file at {:#x}",
            self.name,
            self.pos,
            self.data.len()
        );
        Ok(true)
    }
}

fn scan(data: &[u8], fields: &Value) -> Result<Value> {
    let label = fields["label"].as_str().context("Missing effect label")?;
    let xnb = fields["xnb"] == true;
    let mut groups = Vec::new();
    let mut found = false;
    let offsets = fields["offsets"].as_array();
    let positions: Box<dyn Iterator<Item = usize>> = match offsets {
        Some(list) => Box::new(list.iter().filter_map(Value::as_u64).map(|n| n as usize)),
        None => Box::new(memmem::find_iter(data, b"MGFX")),
    };
    for at in positions {
        let Some(&version @ (5 | 8 | 10)) = data.get(at.saturating_add(4)) else {
            continue;
        };
        let mut effect = Effect {
            data,
            pos: at + if version == 5 { 6 } else { 10 },
            version,
            name: format!("{label} MGFX @{at:#x}"),
        };
        let Ok(Some(shaders)) = effect.header() else {
            continue;
        };
        let mut rows = Vec::new();
        let result = effect.read(shaders, xnb, &mut rows);
        let keep = matches!(result, Ok(true));
        found |= keep;
        // The common GLSLC and stage validators run on these ranges in
        // Python. Report errors after them, in the original reader order.
        let error = result.err().map(|e| e.to_string());
        groups.push(json!([at, keep, rows, error]));
        if error.is_some() {
            return Ok(Value::Array(groups));
        }
    }
    if xnb
        && !found
        && fields["single"] != true
        && (Xnb::plain(data).has_reader()? || contains_reader(&data[..data.len().min(512)]))
    {
        bail!("{label}: an XNB effect without an MGFX version 5, 8 or 10 effect of NVN shaders");
    }
    Ok(Value::Array(groups))
}

fn contains_reader(bytes: &[u8]) -> bool {
    memmem::find(bytes, READER).is_some()
}

// Both an uncompressed XNB (possibly headerless) and the inflated prefix
// of a ZXNB/XNZ have the same .NET type-reader table. Pull only as far as
// the next field, leaving large unrelated assets compressed.
struct Xnb<'a> {
    input: &'a [u8],
    decoder: Option<Decompress>,
    output: Vec<u8>,
    eof: bool,
    limit: usize,
    label: &'a str,
}

impl<'a> Xnb<'a> {
    fn plain(input: &'a [u8]) -> Self {
        Self {
            input,
            decoder: None,
            output: Vec::new(),
            eof: true,
            limit: input.len(),
            label: "",
        }
    }

    fn pull(&mut self, need: usize) -> Result<&[u8]> {
        let Some(decoder) = &mut self.decoder else {
            return Ok(self.input);
        };
        while !self.eof && self.output.len() < need {
            let pos = self.output.len();
            let read = decoder.total_in() as usize;
            self.output
                .resize(need.min(self.limit + 1).min(pos + 65536), 0);
            let status = decoder
                .decompress(
                    &self.input[read..],
                    &mut self.output[pos..],
                    FlushDecompress::None,
                )
                .map_err(|_| anyhow::anyhow!("{}: invalid DEFLATE stream", self.label))?;
            self.output.truncate(decoder.total_out() as usize);
            ensure!(
                self.output.len() <= self.limit,
                "{}: DEFLATE stream expands beyond its {:#x} byte budget",
                self.label,
                self.limit
            );
            self.eof = status == Status::StreamEnd;
            if self.output.len() == pos && decoder.total_in() as usize == read {
                break;
            }
        }
        Ok(&self.output)
    }

    fn varint(&mut self, pos: &mut usize) -> Result<Option<i64>> {
        let mut value = 0;
        for shift in (0..35).step_by(7) {
            let Some(&b) = self.pull(pos.saturating_add(1))?.get(*pos) else {
                return Ok(None);
            };
            *pos += 1;
            value |= i64::from(b & 127) << shift;
            if b < 128 {
                return Ok(Some(value));
            }
        }
        Ok(Some(-1))
    }

    fn has_reader(&mut self) -> Result<bool> {
        let compressed = self.decoder.is_some();
        let head = self.pull(10)?;
        let mut pos = 0;
        if head.starts_with(b"XNB") {
            if head.len() < 10 {
                return Ok(false);
            }
            if head[4] == 5 && head[5] & 0xc0 != 0 {
                return Ok(compressed);
            }
            pos = 10;
        } else if compressed {
            return Ok(false);
        }
        let Some(n @ 0..=0x10000) = self.varint(&mut pos)? else {
            return Ok(false);
        };
        for _ in 0..n {
            let Some(len @ 0..=0x10000) = self.varint(&mut pos)? else {
                return Ok(false);
            };
            let end = pos + len as usize;
            let bytes = self.pull(end + 4)?;
            if bytes.len() < end || (!compressed && bytes.len() < end + 4) {
                ensure!(self.eof, "{}: truncated DEFLATE stream", self.label);
                break;
            }
            if contains_reader(&bytes[pos..end]) {
                return Ok(true);
            }
            pos = end + 4;
        }
        Ok(false)
    }
}

fn inflate(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing XNB label")?;
    let limit = fields["limit"].as_u64().context("Missing XNB budget")? as usize;
    ensure!(limit < isize::MAX as usize, "Invalid XNB budget");
    let xnz = fields["xnz"] == true;
    let input = if xnz {
        // XNZ prepends an uncompressed size to the RFC 1950 zlib stream.
        let [_, _, _, _, cmf, flg, ..] = data else {
            return Ok((Value::Null, vec![]));
        };
        if cmf & 15 != 8 || cmf >> 4 > 7 || u16::from_be_bytes([*cmf, *flg]) % 31 != 0 {
            return Ok((Value::Null, vec![]));
        }
        &data[4..]
    } else {
        data
    };
    let mut xnb = Xnb {
        input,
        decoder: Some(Decompress::new(xnz)),
        output: Vec::new(),
        eof: false,
        limit,
        label,
    };
    // Invalid stream before the XNB signature means an unrelated file
    // sharing the extension (None); a valid non-effect is empty bytes.
    if xnb.pull(10).is_err() {
        return Ok((Value::Null, vec![]));
    }
    if !xnb.has_reader()? {
        return Ok((Value::Bool(true), vec![]));
    }
    let size = xnb.pull(limit + 1)?.len();
    ensure!(xnb.eof, "{label}: truncated DEFLATE stream");
    if xnz && let Some(expected) = word(data, 0) {
        ensure!(
            size == expected as usize,
            "{label}: XNZ declares {expected} bytes, decoded {size}"
        );
    }
    Ok((Value::Bool(true), xnb.output))
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let meta = match fields["op"].as_str() {
        Some("scan") => scan(data, fields)?,
        Some("varint") => {
            let mut pos = fields["pos"].as_u64().context("Invalid XNB offset")? as usize;
            let value = Xnb::plain(data).varint(&mut pos)?;
            json!([value, pos])
        }
        Some("reader") => Value::Bool(Xnb::plain(data).has_reader()?),
        Some("inflate") => return inflate(data, fields),
        _ => bail!("Unknown MonoGame reader"),
    };
    Ok((meta, vec![]))
}
