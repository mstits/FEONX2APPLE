//! MT Framework packages, PlatinumGames objects, Bezel Engine archives and
//! the adjacent shader-cache readers. Adapted from nxnative shader_split.py
//! (MIT). Uncompressed records refer to the caller's buffer by offset.
use crate::split_aplib::{inflate, zlib_error};
use crate::split_binary::{COMPUTE, CTL, GFX, Sections, nvn2, pointer, span, sph, stage, word};
use crate::split_programs::layout;
use crate::split_rdhs::decode_zstd;
use anyhow::{Context, Result, bail, ensure};
use memchr::memmem;
use ruzstd::decoding::FrameDecoder;
use serde_json::{Value, json};

const GLSLC: &[u8] = b"\x91\x68\x86\x19";
const ZSTD: &[u8] = b"\x28\xb5\x2f\xfd";
type Scan = (Value, Vec<u8>);

// DAT and BEA use unpack_from, which is deliberately distinct from the
// shader reader's labelled field() diagnostic on truncated input.
pub(crate) fn unpack(d: &[u8], at: u128, size: usize) -> Result<usize> {
    ensure!(
        at <= isize::MAX as u128,
        "Python int too large to convert to C ssize_t"
    );
    let at = at as usize;
    ensure!(
        at + size <= d.len(),
        "unpack_from requires a buffer of at least {} bytes for unpacking {size} bytes at offset {at} (actual buffer size is {})",
        at + size,
        d.len()
    );
    Ok(at)
}

fn short(d: &[u8], at: usize) -> usize {
    u16::from_le_bytes([d[at], d[at + 1]]) as usize
}

pub(crate) fn terminated(data: &[u8]) -> &[u8] {
    &data[..memchr::memchr(0, data).unwrap_or(data.len())]
}

// A DAT prefix is shared with other formats. A directory mismatch means the
// caller should continue probing, whereas a zero-member DAT is recognized.
fn pgdat(d: &[u8]) -> Result<Value> {
    unpack(d, 4, 20)?;
    let count = word(d, 4);
    if count == 0 {
        return Ok(json!([]));
    }
    let (offsets, names, sizes) = (word(d, 8), word(d, 16), word(d, 20));
    if offsets.max(sizes) + 4 * count > d.len() || names + 4 > d.len() {
        return Ok(Value::Null);
    }
    let width = word(d, names);
    if width > (d.len() - names - 4) / count {
        return Ok(Value::Null);
    }
    let mut rows = Vec::new();
    for i in 0..count {
        let at = word(d, offsets + i * 4);
        let n = word(d, sizes + i * 4);
        if at + n > d.len() {
            return Ok(Value::Null);
        }
        let start = names + 4 + i * width;
        let name = String::from_utf8_lossy(terminated(&d[start..start + width]));
        rows.push(json!([name, at, n]));
    }
    Ok(Value::Array(rows))
}

fn shader(d: &[u8], s: Sections, st: &str, name: String, source: &str) -> Result<Value> {
    if st == "rt" {
        crate::split_binary::check_rt(&d[s.ctl..s.ctl + s.nc], s.nk, source)?;
    }
    s.check(d, st, source)?;
    Ok(s.row(name, st))
}

fn graphics(code: &[u8]) -> Option<&'static str> {
    sph(code.get(0x30..)?)
}

fn pg(d: &[u8], label: &str, st: &str) -> Result<Value> {
    unpack(d, 8, 16)?;
    let s = Sections {
        nc: word(d, 8),
        ctl: word(d, 12),
        nk: word(d, 16),
        code: word(d, 20),
    };
    ensure!(
        s.ctl + s.nc <= d.len() && s.code + s.nk <= d.len(),
        "{label}: shader object sections out of bounds"
    );
    let here = format!("{label} ({st})");
    s.check(d, st, &here)?;
    if st != "cs" {
        let actual = graphics(&d[s.code..s.code + s.nk]).unwrap_or("None");
        ensure!(
            actual == st,
            "{here}: the SPH stage {actual} does not match the object's magic"
        );
    }
    Ok(s.row(format!("{label}#PGSO"), st))
}

fn pg_sized(d: &[u8], label: &str) -> Result<Option<Value>> {
    if d.len() < 12 {
        return Ok(None);
    }
    let prefix = word(d, 0);
    if prefix < 4 || prefix & 3 != 0 || prefix + 8 > d.len() {
        return Ok(None);
    }
    let nk = word(d, prefix);
    let code = prefix + 4;
    let ctl = code + nk + 4;
    if nk < 0x80 || ctl > d.len() {
        return Ok(None);
    }
    let nc = word(d, ctl - 4);
    if nc < 0x760 || ctl + nc != d.len() || !d[ctl..].starts_with(CTL) {
        return Ok(None);
    }
    let body = &d[code..code + nk];
    let st = if body.starts_with(COMPUTE) {
        "cs"
    } else if body.starts_with(GFX) {
        graphics(body)
            .with_context(|| format!("{label}: binding-table shader has an unknown SPH stage"))?
    } else {
        return Ok(None);
    };
    let parts = Sections { ctl, nc, code, nk };
    parts.check(d, st, &format!("{label} ({st})"))?;
    Ok(Some(parts.row(format!("{label}#PGSO"), st)))
}

fn viper(d: &[u8], label: &str) -> Result<Option<Value>> {
    if d.len() < 0x18 + 0x48 || !d.starts_with(GLSLC) {
        return Ok(None);
    }
    let (nk, nc) = (word(d, 4), word(d, 8));
    let ctl = 0x18 + nk;
    if ctl + nc != d.len() || nk == 0 || !nvn2(&d[ctl..]) {
        return Ok(None);
    }
    let code = &d[0x18..ctl];
    let st = stage(&d[ctl..], code, false).with_context(|| {
        let id = d
            .get(ctl + 0x56)
            .map_or_else(|| "None".to_owned(), u8::to_string);
        let magic = code
            .iter()
            .take(4)
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        format!("{label}: a shader binary of no known stage (control +0x56 {id}, code {magic})")
    })?;
    let s = Sections {
        ctl,
        nc,
        code: 0x18,
        nk,
    };
    shader(
        d,
        s,
        st,
        format!("{label}#VIPER"),
        &format!("{label} ({st})"),
    )
    .map(Some)
}

fn octane(d: &[u8], label: &str) -> Result<Option<Value>> {
    if d.len() < 0x768 || !d[8..].starts_with(CTL) {
        return Ok(None);
    }
    let nc = pointer(d, 0);
    if nc < 0x760 || nc + 8 >= d.len() as u128 || nc != word(d, 0x28) as u128 {
        return Ok(None);
    }
    let nc = nc as usize;
    let code = 8 + nc;
    let st = stage(&d[8..code], &d[code..], true)
        .with_context(|| format!("{label}: Octane shader has an unknown stage"))?;
    let s = Sections {
        ctl: 8,
        nc,
        code,
        nk: d.len() - code,
    };
    shader(
        d,
        s,
        st,
        format!("{label}#OCTANE"),
        &format!("{label} ({st})"),
    )
    .map(Some)
}

fn object(d: &[u8], label: &str, tag: Option<&str>) -> Result<Option<Value>> {
    if let Some(st) = tag
        && d.len() >= 0x18
        && d.get(word(d, 12)..).is_some_and(|s| s.starts_with(CTL))
    {
        return pg(d, label, st).map(Some);
    }
    if let Some(row) = pg_sized(d, label)? {
        return Ok(Some(row));
    }
    if let Some(row) = viper(d, label)? {
        return Ok(Some(row));
    }
    if let Some(row) = octane(d, label)? {
        return Ok(Some(row));
    }
    Ok(crate::split_phyre::loose(d, label))
}

fn headed(d: &[u8], c: usize) -> bool {
    if c < 0x28 || d.len().saturating_sub(c) < 0x708 {
        return false;
    }
    let (nc, nk) = (word(d, c - 12), word(d, c - 8));
    d[c - 32..c - 28] == d[4..8]
        && word(d, c - 16) == 0
        && nc >= 0x708
        && nc == word(d, c - 4)
        && word(d, c - 28) == nc + nk
        && nc == word(d, c + 0x20)
        && nk == word(d, c + 0x704)
}

fn spk_row(d: &[u8], s: Sections, label: &str, at: usize) -> Result<Value> {
    let here = format!("{label} SPK @{at:#x}");
    let st = graphics(&d[s.code..s.code + s.nk])
        .with_context(|| format!("{here}: no stage in the SPH"))?;
    s.check(d, st, &here)?;
    Ok(s.row(format!("{label}#MTSPK@{at:#x}"), st))
}

fn spk_headed(d: &[u8], label: &str) -> Result<Value> {
    let mut rows = Vec::new();
    let mut end = 8;
    let mut count = 0;
    for c in memmem::find_iter(d, CTL) {
        count += 1;
        if c < end && !rows.is_empty() {
            continue;
        }
        ensure!(
            c >= end + 0x20 && headed(d, c),
            "{label} SPK: control section at {c:#x} without a shader header"
        );
        let nc = word(d, c - 12);
        let nk = word(d, c - 8);
        let code = c + nc;
        end = code + nk;
        ensure!(
            nk >= 0x34 && end <= d.len() && d[code..].starts_with(GFX),
            "{label} SPK: no graphics code area after the control at {c:#x}"
        );
        rows.push(spk_row(
            d,
            Sections {
                ctl: c,
                nc,
                code,
                nk,
            },
            label,
            c,
        )?);
    }
    ensure!(
        count == rows.len(),
        "{label} SPK: {count} control magics, {} shaders read",
        rows.len()
    );
    Ok(Value::Array(rows))
}

// The first pair fixes the order of every following pair. Never recover by
// silently switching order when a later record is inconsistent.
fn spk(d: &[u8], label: &str) -> Result<Value> {
    let mut c =
        memmem::find(d, CTL).with_context(|| format!("{label} SPK: no shader control section"))?;
    if headed(d, c) {
        return spk_headed(d, label);
    }
    span(d, (c + 0x704) as u128, 4, &format!("{label} SPK"))?;
    let code_first = c
        .checked_sub(word(d, c + 0x704))
        .is_some_and(|g| d[g..].starts_with(GFX));
    let mut rows = Vec::new();
    let mut end = 0;
    loop {
        ensure!(
            c + 0x708 <= d.len() && d[c..].starts_with(CTL),
            "{label} SPK: no complete control header at {c:#x}"
        );
        let (nc, nk) = (word(d, c + 0x20), word(d, c + 0x704));
        let code = if code_first {
            c.checked_sub(nk)
        } else {
            Some(c + nc)
        };
        let Some(code) = code.filter(|&g| {
            nc >= 0x708 && c + nc <= d.len() && g + nk <= d.len() && d[g..].starts_with(GFX)
        }) else {
            bail!("{label} SPK: no matching graphics code area for control at {c:#x}");
        };
        let start = if code_first { code } else { c };
        ensure!(
            end == 0 || start == end,
            "{label} SPK: noncontiguous shader at {start:#x} after {end:#x}"
        );
        rows.push(spk_row(
            d,
            Sections {
                ctl: c,
                nc,
                code,
                nk,
            },
            label,
            start,
        )?);
        end = if code_first { c + nc } else { code + nk };
        if end == d.len() {
            return Ok(Value::Array(rows));
        }
        c = if code_first {
            end + memmem::find(&d[end..], CTL).with_context(|| {
                format!("{label} SPK: last shader ends at {end}, before the end of the package")
            })?
        } else {
            end
        };
    }
}

struct Member {
    name: String,
    offset: usize,
    stored: usize,
    size: usize,
}

#[derive(Clone, Copy)]
struct Arc {
    version: usize,
    width: usize,
}

impl Arc {
    fn step(self) -> usize {
        self.width + if self.version == 9 { 20 } else { 16 }
    }

    fn sizes(self, d: &[u8], start: usize) -> (usize, usize, usize) {
        let mask = if self.version == 7 {
            0x1fff_ffff
        } else {
            u32::MAX as usize
        };
        (
            word(d, start + self.step() - 4),
            word(d, start + self.width + 4),
            word(d, start + self.width + 8) & mask,
        )
    }

    // Empty padding can look like a directory. Prefer real data first,
    // then the wide v7 layout when both candidate tables have equal rank.
    fn rank(self, d: &[u8], count: usize) -> Option<bool> {
        let end = 8 + count * self.step();
        if end > d.len() {
            return None;
        }
        let mut data = false;
        for start in (8..end).step_by(self.step()) {
            let (offset, stored, size) = self.sizes(d, start);
            if (offset, stored, size) == (0, 0, 0) {
                continue;
            }
            if offset < end || offset + stored > d.len() {
                return None;
            }
            data |= stored != 0;
        }
        Some(data)
    }

    fn directory(d: &[u8], label: &str) -> Result<(Self, usize)> {
        span(d, 4, 4, label)?;
        let (version, count) = (short(d, 4), short(d, 6));
        ensure!(
            matches!(version, 7 | 9),
            "{label}: ARC version {version}: only versions 7 and 9 are known"
        );
        let narrow = Self { version, width: 64 };
        let wide = Self {
            version,
            width: 128,
        };
        let rank = (version == 7).then(|| wide.rank(d, count)).flatten();
        if rank == Some(true) {
            return Ok((wide, count));
        }
        let other = narrow.rank(d, count);
        ensure!(
            rank.is_some() || other.is_some(),
            "{label}: ARC v{version} has no complete directory with in-bounds members"
        );
        Ok((if rank >= other { wide } else { narrow }, count))
    }

    fn member(self, d: &[u8], i: usize) -> Member {
        let start = 8 + i * self.step();
        let (offset, stored, size) = self.sizes(d, start);
        let name = terminated(&d[start..start + self.width])
            .iter()
            .copied()
            .map(char::from)
            .collect();
        Member {
            name,
            offset,
            stored,
            size,
        }
    }
}

struct Bea {
    table: u128,
    inline: bool,
    next: u128,
}

impl Bea {
    fn directory(d: &[u8], next: usize) -> Result<(Self, usize)> {
        unpack(d, 0x20, 16)?;
        let table = pointer(d, 0x28);
        let inline = d
            .get(table as usize..)
            .is_some_and(|b| b.starts_with(b"ASST"));
        let next = if next == 0 { table } else { next as u128 };
        Ok((
            Self {
                table,
                inline,
                next,
            },
            pointer(d, 0x20) as usize,
        ))
    }

    fn member(&mut self, d: &[u8], i: usize, label: &str) -> Result<Member> {
        let at = if self.inline {
            self.next
        } else {
            pointer(d, unpack(d, self.table + 8 * i as u128, 8)?)
        };
        ensure!(
            d.get(at as usize..).is_some_and(|b| b.starts_with(b"ASST")),
            "{label}: entry {i} @{at:#x} is not an ASST entry"
        );
        let width = if self.inline {
            word(d, unpack(d, at + 4, 4)?) as u128
        } else {
            0x30
        };
        let lengths = unpack(d, at + 0x14, 8)?;
        let (stored, size) = (word(d, lengths), word(d, lengths + 4));
        ensure!(width != 0, "{label}: empty ASST entry at {at:#x}");
        self.next = at + width;
        let tail = unpack(d, self.next.saturating_sub(16), 16)?;
        let offset = pointer(d, tail).min(d.len() as u128) as usize;
        let name = unpack(d, pointer(d, tail + 8), 2)?;
        let end = (name + 2 + short(d, name)).min(d.len());
        let name = String::from_utf8_lossy(&d[name + 2..end]).into_owned();
        // The original archive reader slices these two fields before
        // comparing decoded length, so a clipped member remains diagnosable.
        Ok(Member {
            name,
            offset,
            stored: stored.min(d.len() - offset),
            size,
        })
    }
}

fn zlib_header(d: &[u8]) -> bool {
    d.first_chunk::<2>().is_some_and(|&[a, b]| {
        (a & 15) == 8 && a >> 4 <= 7 && u16::from_be_bytes([a, b]).is_multiple_of(31)
    })
}

impl Member {
    fn read_arc(mut self, d: &[u8], arc: Arc, label: &str, out: &mut Vec<u8>) -> Result<Value> {
        let input = &d[self.offset..self.offset + self.stored];
        let start = out.len();
        let mut compressed = self.size != self.stored;
        if compressed || (arc.version == 9 && zlib_header(input)) {
            let result = inflate(input, out, start + self.size + 1);
            let actual = out.len() - start;
            if compressed {
                let consumed = result.map_err(|e| {
                    anyhow::anyhow!(
                        "{label}#{}: invalid ARC zlib stream: {}",
                        self.name,
                        zlib_error(&e)
                    )
                })?;
                ensure!(
                    consumed.is_some() && actual == self.size,
                    "{label}#{}: incomplete ARC zlib stream or {actual:#x} bytes, the entry says {:#x}",
                    self.name,
                    self.size
                );
            } else {
                // In v9 even a member whose stored and raw sizes agree can
                // be compressed. Only a complete, exact stream overrides it.
                compressed =
                    matches!(result, Ok(Some(n)) if n == input.len()) && actual == self.size;
                if !compressed {
                    out.truncate(start);
                }
            }
        }
        self.name = self.name.replace('\\', "/");
        Ok(json!([
            self.name,
            if compressed { start } else { self.offset },
            self.size,
            compressed
        ]))
    }

    fn read_bea(
        self,
        d: &[u8],
        label: &str,
        out: &mut Vec<u8>,
        decoder: &mut FrameDecoder,
    ) -> Result<Value> {
        let input = &d[self.offset..self.offset + self.stored];
        let compressed = input.starts_with(ZSTD);
        let start = if compressed { out.len() } else { self.offset };
        let size = if compressed {
            decode_zstd(input, out, decoder, self.size).map_err(|e| anyhow::anyhow!("zstd: {e}"))?
        } else {
            self.stored
        };
        ensure!(
            size == self.size,
            "{label}/{}: {size:#x} bytes, the entry says {:#x}",
            self.name,
            self.size
        );
        Ok(json!([self.name, start, size, compressed]))
    }
}

enum Directory {
    Arc(Arc),
    Bea(Bea),
}

// Yield batches with a bounded amount of decoded data. An error belongs
// after any preceding rows so earlier nested readers still run first.
fn members(d: &[u8], label: &str, arc: bool, cursor: &Value) -> Result<Scan> {
    let [mut i, next] =
        serde_json::from_value::<Option<[usize; 2]>>(cursor.clone())?.unwrap_or_default();
    let mut rows = Vec::new();
    let mut decoded = Vec::new();
    let mut error = None;
    let mut pos = 0;
    let mut decoder = FrameDecoder::new();
    let (mut directory, count) = if arc {
        let (dir, n) = Arc::directory(d, label)?;
        (Directory::Arc(dir), n)
    } else {
        let (dir, n) = Bea::directory(d, next)?;
        (Directory::Bea(dir), n)
    };
    while i < count && rows.len() < 4096 && decoded.len() < 8 << 20 {
        let start = decoded.len();
        let entry = match &mut directory {
            Directory::Arc(dir) => dir.member(d, i).read_arc(d, *dir, label, &mut decoded),
            Directory::Bea(dir) => dir.member(d, i, label).and_then(|entry| {
                if dir.inline {
                    pos = dir.next as usize;
                }
                entry.read_bea(d, label, &mut decoded, &mut decoder)
            }),
        };
        match entry {
            Ok(row) => rows.push(row),
            Err(e) => {
                decoded.truncate(start);
                error = Some(e.to_string());
                break;
            }
        }
        i += 1;
    }
    let cursor = (i < count && error.is_none()).then_some([i, pos]);
    Ok((
        Value::Array(vec![Value::Array(rows), json!(cursor), json!(error)]),
        decoded,
    ))
}

fn sdc_index(d: &[u8], label: &str, combined: bool) -> Result<Value> {
    span(d, 0, 12, label)?;
    let (blocks, total, size) = (word(d, 0), word(d, 4), word(d, 8));
    if combined {
        ensure!(
            blocks == 20230112 && total == d.len() - 12 && (1..=1 << 30).contains(&size),
            "{label}: invalid combined shader cache header"
        );
        return Ok(json!([[12, total, size]]));
    }
    let data = d.len().saturating_sub(size);
    ensure!(
        data >= 16 && blocks != 0 && blocks <= (data - 16) / 8,
        "{label}: invalid indexed shader cache header"
    );
    let mut rows = Vec::new();
    let (mut at, mut count, mut offset) = (16usize, 0, data);
    for i in 0..blocks {
        span(d, at as u128, 8, label)?;
        let (stored, entries) = (word(d, at), word(d, at + 4));
        at += 8;
        ensure!(
            at + 12 * entries <= data && stored > 0 && offset + stored <= d.len(),
            "{label}: invalid shader cache block {i}"
        );
        for _ in 0..entries {
            // A hash can occur more than once with a different name suffix.
            span(d, (at + 8) as u128, 4, label)?;
            at += 12 + word(d, at + 8);
            ensure!(at <= data, "{label}: invalid shader cache block {i}");
        }
        rows.push(json!([offset, stored, null]));
        offset += stored;
        count += entries;
    }
    ensure!(
        at == data && count == total && offset == d.len(),
        "{label}: shader cache block sizes do not fill the file"
    );
    Ok(Value::Array(rows))
}

fn sdc_shaders(body: &[u8], label: &str, offset: usize, rows: &mut Vec<Value>) -> Result<()> {
    let mut end = 0;
    for c in memmem::find_iter(body, CTL) {
        if c < end + 32 || pointer(body, c - 32) != 32 {
            continue;
        }
        let here = format!("{label}#SDC@{offset:#x}:{:#x}", c - 32);
        let nc = pointer(body, c - 24);
        let nk = pointer(body, c - 16);
        let rel = pointer(body, c - 8);
        let minimum = if nvn2(&body[c..]) { 0x48 } else { 0x754 };
        ensure!(
            nc >= minimum && rel == 32 + nc && nk != 0,
            "{here}: invalid shader record lengths"
        );
        let (nc, nk) = (nc as usize, nk as usize);
        span(body, c as u128, nc, &here)?;
        let code = span(body, (c + nc) as u128, nk, &here)?;
        end = code + nk;
        let st = stage(&body[c..code], &body[code..end], true)
            .with_context(|| format!("{here}: unknown stage"))?;
        let s = Sections {
            ctl: c,
            nc,
            code,
            nk,
        };
        rows.push(shader(body, s, st, here.clone(), &here)?);
    }
    Ok(())
}

fn sdc_block(d: &[u8], label: &str, fields: &Value) -> Result<Scan> {
    let (offset, stored, expected): (usize, usize, Option<usize>) =
        serde_json::from_value(fields["block"].clone())?;
    span(d, offset as u128, stored, label)?;
    let here = format!("{label} block at {offset:#x}");
    let budget = expected.unwrap_or_else(|| stored.saturating_mul(256).clamp(1 << 20, 1 << 30));
    ensure!(
        budget <= 1 << 30,
        "{label}: invalid combined shader cache header"
    );
    let mut body = Vec::new();
    let consumed = inflate(&d[offset..offset + stored], &mut body, budget + 1)
        .map_err(|e| anyhow::anyhow!("{here}: invalid zlib stream ({})", zlib_error(&e)))?;
    ensure!(
        consumed == Some(stored)
            && body.len() <= budget
            && expected.is_none_or(|n| n == body.len()),
        "{here}: zlib stream does not match its declared or bounded size"
    );
    let mut rows = Vec::new();
    if fields["scan"] == true {
        sdc_shaders(&body, label, offset, &mut rows)?;
    }
    Ok((Value::Array(rows), body))
}

fn nvbc(d: &[u8], descriptor: u128, source: &str, name: &str) -> Result<Value> {
    let table = span(
        d,
        descriptor,
        0x40,
        &format!("{source} platform descriptors"),
    )?;
    for platform in 0..4 {
        let p = table + platform * 16;
        let (offset, len, kind) = (pointer(d, p), word(d, p + 8), word(d, p + 12));
        ensure!(
            kind == platform,
            "{source}: platform descriptor {platform} has kind {kind}"
        );
        let off = span(
            d,
            offset,
            len,
            &format!("{source} platform {platform} data"),
        )?;
        if platform != 3 {
            continue;
        }
        let payload = &d[off..off + len];
        span(payload, 0, 0x28, &format!("{source} NVBC"))?;
        ensure!(
            payload.starts_with(b"NVBC\0\0\0\0"),
            "{source}: unknown NVBC tag"
        );
        let (nout, nref) = (pointer(payload, 8), pointer(payload, 16));
        ensure!(
            0x28 + nout + nref == len as u128,
            "{source}: NVBC output and reflection lengths do not match the data size"
        );
        let output = &payload[0x28..0x28 + nout as usize];
        ensure!(
            output.starts_with(GLSLC) && layout(output, 0)[0] == output.len(),
            "{source}: invalid NVBC GLSLC output length or tag"
        );
        // The existing program scanner must see only the output, never
        // reflection bytes or the payloads for the other three platforms.
        return Ok(json!([name, null, off + 0x28, output.len()]));
    }
    unreachable!()
}

fn civbsf(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    let here = format!("{label} CIVBSF");
    span(d, 0, 0x90, &here)?;
    let version = word(d, 8);
    let stride = match version {
        0x1118 => 0x48,
        0x1218 => 0x50,
        _ => bail!("{here}: unknown revision {version:#x}"),
    };
    let size = word(d, 12);
    ensure!(
        size == d.len(),
        "{here}: file size {size:#x} does not match {:#x} bytes",
        d.len()
    );
    let table = pointer(d, 0x20);
    let count = word(d, 0x68);
    ensure!(table >= 0x90, "{here}: shader table overlaps the header");
    let table = span(d, table, count * stride, &format!("{here} shader table"))?;
    for i in 0..count {
        let entry = table + i * stride;
        let source = format!("{here} shader {i}");
        let name = format!("{label}#CIVBSF@{entry:#x}");
        let descriptor = pointer(d, entry + 8);
        if version == 0x1118 {
            rows.push(nvbc(d, descriptor, &source, &name)?);
            continue;
        }
        let desc = span(d, descriptor, 16, &format!("{source} descriptor"))?;
        let len = pointer(d, desc + 8) as usize;
        let off = span(d, pointer(d, desc), len, &format!("{source} data"))?;
        let payload = &d[off..off + len];
        span(payload, 0, 16, &source)?;
        let (tag, nk, nc) = (word(payload, 0), word(payload, 4), word(payload, 8));
        ensure!(tag == 0xff00ff00, "{source}: unknown data tag {tag:#x}");
        ensure!(
            16 + nk + nc == len,
            "{source}: code and control lengths do not match the data size"
        );
        let code = off + 16;
        let ctl = code + nk;
        let st = stage(&d[ctl..ctl + nc], &d[code..ctl], true)
            .with_context(|| format!("{source}: unknown shader stage"))?;
        rows.push(shader(
            d,
            Sections { ctl, nc, code, nk },
            st,
            name,
            &source,
        )?);
    }
    Ok(())
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<Scan> {
    let label = fields["label"]
        .as_str()
        .context("Missing shader reader label")?;
    let mode = fields["mode"]
        .as_str()
        .context("Missing shader reader mode")?;
    let tag = fields["stage"].as_str();
    let single = |row: Option<Value>| Value::Array(row.into_iter().collect());
    let result = match mode {
        "pgdat" => pgdat(d)?,
        "pg" => single(Some(pg(d, label, tag.context("Missing shader stage")?)?)),
        "pg-sized" => single(pg_sized(d, label)?),
        "viper" => viper(d, label)?.map_or(Value::Null, |row| single(Some(row))),
        "octane" => single(octane(d, label)?),
        "object" => single(object(d, label, tag)?),
        "spk" => spk(d, label)?,
        "spk-headed" => spk_headed(d, label)?,
        "headed" => Value::Bool(fields["c"].as_u64().is_some_and(|c| headed(d, c as usize))),
        "arc" | "bea" => return members(d, label, mode == "arc", &fields["cursor"]),
        "sdc-index" => sdc_index(d, label, fields["combined"] == true)?,
        "sdc-block" => return sdc_block(d, label, fields),
        "civ" => {
            let mut rows = Vec::new();
            if let Err(e) = civbsf(d, label, &mut rows) {
                // Any earlier GLSLC callback takes precedence.
                rows.push(Value::String(format!("{e:#}")));
            }
            Value::Array(rows)
        }
        _ => bail!("Unknown shader reader {mode}"),
    };
    Ok((result, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_spk_orders_preserve_control_and_code_locations() -> Result<()> {
        for n in 0..256usize {
            let (nc, nk) = (0x760 + n, 0x80 + n);
            let mut ctl = vec![0; nc];
            ctl[..4].copy_from_slice(CTL);
            ctl[0x20..0x24].copy_from_slice(&(nc as u32).to_le_bytes());
            ctl[0x704..0x708].copy_from_slice(&(nk as u32).to_le_bytes());
            let mut code = vec![0; nk];
            code[..4].copy_from_slice(GFX);
            code[0x30..0x34].copy_from_slice(&(0x400_u32).to_le_bytes());
            for code_first in [true, false] {
                let mut data = vec![0; n];
                let (c, k) = if code_first {
                    data.extend_from_slice(&code);
                    data.extend_from_slice(&ctl);
                    (n + nk, n)
                } else {
                    data.extend_from_slice(&ctl);
                    data.extend_from_slice(&code);
                    (n, n + nc)
                };
                let rows = spk(&data, "raw")?;
                assert_eq!(
                    rows,
                    json!([[format!("raw#MTSPK@{n:#x}"), "vs", c, nc, k, nk]])
                );
                data.pop();
                assert!(spk(&data, "raw").is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn failed_probes_and_wide_offsets_do_not_match() -> Result<()> {
        let d = [0xff; 128];
        assert!(pgdat(&d)?.is_null());
        assert!(object(&d, "probe", None)?.is_none());
        assert!(unpack(&d, u64::MAX as u128, 8).is_err());
        assert!(!headed(&d, usize::MAX));
        assert!(!zlib_header(&[0x78]));
        assert!(!zlib_header(&[0x78, 0x9d]));
        assert!(zlib_header(&[0x78, 0x9c]));
        Ok(())
    }
}
