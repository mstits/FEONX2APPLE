//! Decode a module's exception metadata once for the guest code rewriter.
//! The on-disk EH table order and the sorted FDE ranges serve different callers.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    io::{self, BufWriter, Read, Write},
    path::PathBuf,
};

#[derive(Clone, Copy)]
struct Image<'a> {
    data: &'a [u8],
    base: i64,
}

struct Fields<'a> {
    image: Image<'a>,
    pos: usize,
}

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let bytes = self
            .image
            .data
            .get(self.pos..)
            .and_then(<[u8]>::first_chunk::<N>)
            .context("Truncated unwind metadata")?;
        self.pos += N;
        Ok(*bytes)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take::<1>()?[0])
    }

    fn word(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }

    fn uleb(&mut self) -> Result<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            ensure!(shift < 63 || byte <= 1, "Oversized unwind integer");
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        bail!("Unterminated unwind integer")
    }

    fn field(&mut self, enc: u8) -> Result<i64> {
        let offset = self.pos;
        let value = match enc & 15 {
            0 | 4 => i64::try_from(u64::from_le_bytes(self.take()?))?,
            1 => i64::try_from(self.uleb()?)?,
            2 => i64::from(u16::from_le_bytes(self.take()?)),
            3 => i64::from(self.word()?),
            10 => i64::from(i16::from_le_bytes(self.take()?)),
            11 => i64::from(i32::from_le_bytes(self.take()?)),
            12 => i64::from_le_bytes(self.take()?),
            _ => bail!("pointer encoding {enc:#x} at {offset:#x}"),
        };
        // The indirect bit does not affect the address in this module image.
        let base = match enc & 0x70 {
            0x10 => offset as i64,
            0x30 => self.image.base,
            _ => 0,
        };
        value.checked_add(base).context("Unwind address overflow")
    }
}

#[derive(Clone, Copy)]
struct Encoding {
    pc: u8,
    lsda: Option<u8>,
}

#[derive(Default)]
struct Unwind {
    table: Vec<[i64; 2]>,
    ranges: Vec<[i64; 2]>,
    calls: Vec<[i64; 3]>,
}

impl<'a> Image<'a> {
    fn at(self, pos: i64) -> Result<Fields<'a>> {
        let pos = usize::try_from(pos)?;
        ensure!(pos <= self.data.len(), "Invalid unwind offset");
        Ok(Fields { image: self, pos })
    }

    fn encoding(self, cie: i64) -> Result<Encoding> {
        let mut f = self.at(cie)?;
        f.take::<8>()?;
        let version = f.byte()?;
        let tail = &self.data[f.pos..];
        let end = tail
            .iter()
            .position(|&c| c == 0)
            .context("Unterminated CIE augmentation")?;
        let aug = &tail[..end];
        f.pos += end + 1;
        if version >= 4 {
            f.take::<2>()?;
        }
        f.uleb()?; // Code alignment.
        while f.byte()? & 128 != 0 {} // Signed data alignment.
        if version == 1 {
            f.byte()?;
        } else {
            f.uleb()?;
        }
        let mut pc = 0;
        let mut lsda = None;
        if let Some(fields) = aug.strip_prefix(b"z") {
            f.uleb()?;
            for &name in fields {
                match name {
                    b'R' => pc = f.byte()?,
                    b'L' => lsda = Some(f.byte()?),
                    b'P' => {
                        let enc = f.byte()?;
                        f.field(enc)?;
                    }
                    _ => {}
                }
            }
            // Without a personality, L can designate private runtime data.
            if !fields.contains(&b'P') || lsda == Some(0xff) {
                lsda = None;
            }
        }
        Ok(Encoding { pc, lsda })
    }

    fn records(self, start: i64, cies: &mut HashMap<i64, Encoding>) -> Result<Vec<[i64; 2]>> {
        let mut table = Vec::new();
        let mut record = usize::try_from(start)?;
        let has_entry = self.data[..4] != [0; 4];
        while self.data.len().saturating_sub(record) >= 8 {
            let mut f = self.at(record as i64)?;
            let length = f.word()?;
            let id = i64::from(f.word()?);
            let next = record + 4 + length as usize;
            if length < 4 || length == u32::MAX || next > self.data.len() {
                break;
            }
            let offset = record as i64;
            if id == 0 {
                cies.insert(offset, self.encoding(offset)?);
            } else if let Some(enc) = cies.get(&(offset + 4 - id))
                && enc.pc != 0xff
            {
                let pc = f.field(enc.pc)?;
                let size = f.field(enc.pc & 15)?;
                if size > 0
                    && (0..self.data.len() as i64).contains(&pc)
                    && pc != offset + 8
                    && (has_entry || pc != 0)
                {
                    table.push([pc, offset]);
                }
            }
            record = next;
        }
        Ok(table)
    }

    fn table(
        self,
        module: i64,
        end: i64,
        cies: &mut HashMap<i64, Encoding>,
    ) -> Result<Vec<[i64; 2]>> {
        if self.base == end && self.base != module {
            return self.records(self.base, cies);
        }
        if end - self.base < 4 {
            return Ok(Vec::new());
        }
        let mut h = self.at(self.base)?;
        if h.byte()? != 1 {
            return Ok(Vec::new());
        }
        let [ptr, count, item] = h.take()?;
        let start = (ptr != 0xff).then(|| h.field(ptr)).transpose()?;
        if count == 0xff || matches!(item, 0 | 0xff) {
            return match start {
                Some(offset) => self.records(offset, cies),
                None => Ok(Vec::new()),
            };
        }
        let n = h.field(count)?;
        // Every entry consumes at least two bytes, even for ULEB128.
        ensure!(
            n <= ((self.data.len() - h.pos) / 2) as i64,
            "Truncated unwind search table"
        );
        let mut table = Vec::new();
        for _ in 0..n {
            table.push([h.field(item)?, h.field(item)?]);
        }
        Ok(table)
    }

    fn function(
        self,
        offset: i64,
        cies: &mut HashMap<i64, Encoding>,
        out: &mut Unwind,
        ranges: bool,
        pads: bool,
    ) -> Result<()> {
        let mut f = self.at(offset)?;
        f.word()?;
        let cie = offset + 4 - i64::from(f.word()?);
        let enc = match cies.entry(cie) {
            std::collections::hash_map::Entry::Occupied(e) => *e.get(),
            std::collections::hash_map::Entry::Vacant(e) => *e.insert(self.encoding(cie)?),
        };
        let start = f.field(enc.pc)?;
        let size = f.field(enc.pc & 15)?;
        let end = start.checked_add(size).context("FDE range overflow")?;
        if ranges {
            out.ranges.push([start, end]);
        }
        if pads && let Some(lsda) = enc.lsda {
            let mark = out.calls.len();
            if self
                .call_sites(f, lsda, start, end, &mut out.calls)
                .is_err()
            {
                // A nonstandard or malformed LSDA invalidates this FDE's pads only.
                out.calls.truncate(mark);
            }
        }
        Ok(())
    }

    fn call_sites(
        self,
        mut f: Fields<'a>,
        lsda: u8,
        start: i64,
        end: i64,
        calls: &mut Vec<[i64; 3]>,
    ) -> Result<()> {
        f.uleb()?;
        let pointer = f.field(lsda)?;
        if pointer == 0 {
            return Ok(());
        }
        let mut row = self.at(pointer)?;
        let lp = row.byte()?;
        let base = if lp == 0xff { start } else { row.field(lp)? };
        if row.byte()? != 0xff {
            row.uleb()?;
        }
        let enc = row.byte()? & 15;
        let length = usize::try_from(row.uleb()?)?;
        let limit = row
            .pos
            .checked_add(length)
            .context("Invalid call-site table length")?;
        ensure!(limit <= self.data.len(), "Truncated call-site table");
        while row.pos < limit {
            let offset = row.field(enc)?;
            let len = row.field(enc)?;
            let landing = row.field(enc)?;
            row.uleb()?;
            let lo = start
                .checked_add(offset)
                .context("Call-site offset overflow")?;
            let hi = lo.checked_add(len).context("Call-site length overflow")?;
            ensure!(hi <= end, "Call site outside its function");
            if landing != 0 {
                let pad = base.checked_add(landing).context("Landing pad overflow")?;
                ensure!(
                    (start..end).contains(&pad),
                    "Landing pad outside its function"
                );
                calls.push([pad, lo, hi]);
            }
        }
        Ok(())
    }
}

fn parse(data: &[u8], mode: &str) -> Result<Unwind> {
    let mut image = Image { data, base: 0 };
    let module = i64::from(image.at(4)?.word()?);
    let mut header = image.at(module)?;
    ensure!(header.take::<4>()? == *b"MOD0", "no MOD0");
    header.take::<12>()?;
    let start = module + i64::from(i32::from_le_bytes(header.take()?));
    let end = module + i64::from(i32::from_le_bytes(header.take()?));
    image.base = start;
    let mut cies = HashMap::new();
    let mut out = Unwind {
        table: image.table(module, end, &mut cies)?,
        ..Unwind::default()
    };
    if mode == "table" {
        return Ok(out);
    }
    let ranges = mode != "pads";
    let pads = mode != "ranges";
    for i in 0..out.table.len() {
        let offset = out.table[i][1];
        let result = image.function(offset, &mut cies, &mut out, ranges, pads);
        if ranges {
            result?;
        }
    }
    if mode != "all" {
        out.table.clear();
    }
    out.ranges.sort_unstable();
    Ok(out)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [mode, size] = args else {
        bail!("Expected module-unwind MODE BYTES")
    };
    let mode = mode.to_str().context("Invalid unwind command")?;
    ensure!(
        matches!(mode, "table" | "ranges" | "pads" | "all"),
        "Unknown unwind mode"
    );
    let size: usize = size.to_str().context("Invalid module length")?.parse()?;
    let mut data = Vec::new();
    let limit = size.checked_add(1).context("Module length overflow")?;
    data.try_reserve_exact(limit)?;
    io::stdin()
        .lock()
        .take(limit as u64)
        .read_to_end(&mut data)?;
    ensure!(data.len() == size, "Module length mismatch");
    let out = parse(&data, mode)?;
    let mut writer = BufWriter::new(io::stdout().lock());
    for count in [out.table.len(), out.ranges.len(), out.calls.len()] {
        writer.write_all(&(count as u64).to_le_bytes())?;
    }
    for value in out
        .table
        .iter()
        .chain(&out.ranges)
        .flatten()
        .chain(out.calls.iter().flatten())
    {
        writer.write_all(&value.to_le_bytes())?;
    }
    writer.flush()?;
    Ok(())
}
