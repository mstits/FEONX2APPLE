//! Read-only RTCore metadata. Variable-length byte fields are represented by
//! absolute [start, end) spans into the caller's immutable metadata, so the
//! bridge need not serialize the same opaque bytes at several nesting levels.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) fn unhex(value: &str) -> Result<Vec<u8>> {
    fn nibble(b: u8) -> Result<u8> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => bail!("invalid hexadecimal byte"),
        }
    }
    let (pairs, rest) = value.as_bytes().as_chunks::<2>();
    ensure!(rest.is_empty(), "incomplete hexadecimal byte");
    pairs
        .iter()
        .map(|&[a, b]| Ok(nibble(a)? << 4 | nibble(b)?))
        .collect()
}

fn span<'a>(data: &'a [u8], offset: usize, size: usize, label: &str) -> Result<&'a [u8]> {
    data.get(offset..)
        .and_then(|tail| tail.get(..size))
        .with_context(|| format!("{label} outside input"))
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().expect("four-byte field"))
}

fn wide(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("eight-byte field"))
}

// Alignment is relative to the beginning of the metadata, including padding
// before each length. Bound every count by its minimum serialized stride.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, size: usize) -> Result<&'a [u8]> {
        let bytes = self
            .data
            .get(self.pos..)
            .and_then(|tail| tail.get(..size))
            .context("truncated inner record")?;
        self.pos += size;
        Ok(bytes)
    }

    fn align(&mut self, n: usize) -> Result<()> {
        self.take(self.pos.wrapping_neg() & (n - 1))?;
        Ok(())
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(word(self.take(4)?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(wide(self.take(8)?))
    }

    fn words<const N: usize>(&mut self) -> Result<[u32; N]> {
        self.align(4)?;
        let bytes = self.take(N * 4)?.as_chunks::<4>().0;
        Ok(std::array::from_fn(|i| u32::from_le_bytes(bytes[i])))
    }

    fn count(&mut self, stride: usize) -> Result<usize> {
        self.align(8)?;
        let count = self.u64()?;
        ensure!(
            count <= ((self.data.len() - self.pos) / stride) as u64,
            "inner count exceeds remaining input"
        );
        Ok(count as usize)
    }

    fn vector(&mut self, stride: usize) -> Result<&'a [u8]> {
        let n = self.count(stride)?;
        self.take(n * stride)
    }

    fn name(&mut self) -> Result<&'a str> {
        let raw = self.vector(1)?;
        ensure!(
            !raw.is_empty() && !raw.contains(&0),
            "empty or embedded-NUL symbol name"
        );
        std::str::from_utf8(raw).map_err(|_| anyhow::anyhow!("invalid UTF-8 symbol name"))
    }

    fn region(&mut self) -> Result<Value> {
        let start = self.pos;
        let name = self.name()?;
        let fields = self.words::<17>()?;
        self.align(8)?;
        let bytes = self.take(64)?.as_chunks::<8>().0;
        let wide_fields: [u64; 8] = std::array::from_fn(|i| u64::from_le_bytes(bytes[i]));
        for _ in 0..self.count(72)? {
            self.name()?;
            self.align(4)?;
            self.take(64)?;
        }
        // Each pair starts aligned to eight: u32, padding, u64.
        self.vector(16)?;
        self.take(1)?;
        self.align(4)?;
        self.take(4)?;
        self.vector(8)?;
        self.take(2)?;
        Ok(json!({
            "name": name, "fields": fields, "wide_fields": wide_fields, "raw": [start, self.pos]
        }))
    }

    fn entry(&mut self) -> Result<Value> {
        let start = self.pos;
        let name = self.name()?;
        let fields = self.words::<9>()?;
        let fields_offset = self.pos - 36;
        let flags = [self.pos, self.pos + 9];
        self.take(9)?;
        self.align(4)?;
        self.take(4)?;
        let regions = (0..self.count(80)?)
            .map(|_| self.region())
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            fields[0] as usize == regions.len(),
            "entry region count disagrees with inner records"
        );
        self.align(4)?;
        self.take(4)?;
        self.vector(12)?;
        self.align(4)?;
        self.take(6)?;
        self.align(4)?;
        self.take(4)?;
        let mut entry = json!({
            "name": name, "fields": fields, "flags": flags,
            "fields_offset": fields_offset, "raw": [start, self.pos]
        });
        entry["regions"] = Value::Array(regions);
        Ok(entry)
    }

    fn resource(&mut self) -> Result<Value> {
        let start = self.pos;
        let name = self.name()?;
        self.align(4)?;
        let kind = self.u32()?;
        self.align(8)?;
        let (size, alignment, offset) = (self.u64()?, self.u64()?, self.u64()?);
        ensure!(
            alignment.is_power_of_two(),
            "resource alignment is not a power of two"
        );
        ensure!(
            offset.is_multiple_of(alignment),
            "misaligned resource offset"
        );
        offset
            .checked_add(size)
            .context("resource extent overflows u64")?;
        let len = self.vector(1)?.len();
        let data = [self.pos - len, self.pos];
        self.align(4)?;
        let f0 = self.u32()?;
        self.align(8)?;
        let fields = (f0, self.u64()?, self.u32()?);
        Ok(json!({
            "name": name, "kind": kind, "size": size, "alignment": alignment, "offset": offset,
            "data": data, "fields": fields, "raw": [start, self.pos]
        }))
    }
}

struct Inner {
    fingerprint: [u8; 16],
    entries: Vec<Value>,
    resources: Vec<Value>,
    native_stack: u32,
    fields: [u32; 3],
}

fn inner(metadata: &[u8], start: usize, size: usize, tagged: bool) -> Result<Inner> {
    span(metadata, start, size, "inner module")?;
    let mut r = Reader {
        data: &metadata[..start + size],
        pos: start,
    };
    if tagged {
        ensure!(r.u32()? == 2, "unknown inner metadata version");
    }
    let fingerprint = r.take(16)?.try_into()?;
    r.vector(1)?;
    r.align(8)?;
    r.take(0xc5)?; // Compiler options remain in the original metadata.
    r.vector(1)?;
    r.take(3)?;
    r.align(4)?;
    r.take(4)?;
    ensure!(
        r.count(1)? == 0,
        "unsupported nonempty module parameter list"
    );
    r.take(4)?;
    r.name()?;
    r.align(8)?;
    let native_stack = word(&r.take(0x24)?[8..12]);
    r.take(4)?;
    for _ in 0..r.count(48)? {
        r.align(4)?;
        r.take(8)?;
        r.vector(8)?;
        r.vector(4)?;
        r.align(4)?;
        r.take(9)?;
        r.vector(24)?;
        r.vector(4)?;
    }
    let entries = (0..r.count(80)?)
        .map(|_| r.entry())
        .collect::<Result<_>>()?;
    for _ in 0..r.count(20)? {
        r.name()?;
        r.align(4)?;
        r.take(12)?;
    }
    r.take(1)?;
    for _ in 0..2 {
        for _ in 0..r.count(16)? {
            r.name()?;
            r.align(8)?;
            r.take(8)?;
        }
    }
    for _ in 0..r.count(16)? {
        r.name()?;
        for _ in 0..r.count(8)? {
            r.name()?;
        }
    }
    r.align(4)?;
    let (a, b) = (r.u32()?, r.u32()?);
    let resources = (0..r.count(56)?)
        .map(|_| r.resource())
        .collect::<Result<_>>()?;
    r.take(1)?;
    r.align(4)?;
    let fields = [a, b, r.u32()?];
    r.vector(1)?;
    ensure!(r.pos == r.data.len(), "unconsumed inner metadata variant");
    Ok(Inner {
        fingerprint,
        entries,
        resources,
        native_stack,
        fields,
    })
}

fn table<'a>(data: &'a [u8], offset: usize, count: usize, label: &str) -> Result<&'a [[u8; 4]]> {
    ensure!(offset.is_multiple_of(4), "misaligned {label}");
    ensure!(
        count <= data.len().saturating_sub(offset) / 4,
        "{label} count exceeds input"
    );
    Ok(span(data, offset, count * 4, label)?.as_chunks::<4>().0)
}

pub(crate) fn parse_module(
    metadata: &[u8],
    code_len: usize,
    expected: Option<&[u8]>,
) -> Result<Value> {
    ensure!(
        code_len > 0 && code_len.is_multiple_of(16),
        "code is empty or not 16-byte aligned"
    );
    let header = span(metadata, 0, 56, "outer header")?.as_chunks::<4>().0;
    let h: [usize; 14] = std::array::from_fn(|i| u32::from_le_bytes(header[i]) as usize);
    let (start, count) = (h[3], h[4]);
    ensure!(
        start >= 56 && start.is_multiple_of(8),
        "misaligned inner metadata"
    );
    ensure!(count > 0, "invalid outer region count");

    // Older serializers omit the selector table, shifting the remaining
    // fields one word left. The final word must then be alignment padding.
    let has_selectors = (1..=count).contains(&h[11]) && h[8] >= start && h[12] >= start;
    let base = if has_selectors {
        9
    } else {
        ensure!(
            (1..=count).contains(&h[10]) && h[11] >= start && h[13] == 0,
            "invalid outer entry count"
        );
        8
    };
    let (nrel, rel_offset, entries) = (h[base], h[base + 1], h[base + 2]);
    let starts = table(metadata, h[5], count, "region starts")?;
    let sizes = table(metadata, h[6], count, "region sizes")?;
    let names = table(metadata, h[7], count, "region names")?;
    let selectors = has_selectors
        .then(|| table(metadata, h[8], count, "region selectors"))
        .transpose()?;
    let counts: Vec<_> = table(metadata, h[base + 3], entries, "entry region counts")?
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    ensure!(
        !counts.contains(&0) && counts.iter().map(|&n| n as usize).sum::<usize>() == count,
        "entry regions do not cover region table"
    );
    // Keep symbol names borrowed until inner and outer records agree.
    let mut regions = Vec::new();
    let mut extents = HashMap::<u32, u32>::new();
    for i in 0..count {
        let offset = u32::from_le_bytes(starts[i]);
        let size = u32::from_le_bytes(sizes[i]);
        ensure!(
            offset.is_multiple_of(16) && size.is_multiple_of(16) && size > 0,
            "unaligned or empty region"
        );
        ensure!(
            offset as usize + size as usize <= code_len,
            "region code outside input"
        );
        let n = u32::from_le_bytes(names[i]) as usize;
        ensure!(n < metadata.len(), "region name outside metadata");
        let raw = &metadata[n..];
        let end = raw
            .iter()
            .position(|&b| b == 0)
            .filter(|&n| n > 0)
            .context("empty or unterminated region name")?;
        let name = std::str::from_utf8(&raw[..end])
            .map_err(|_| anyhow::anyhow!("invalid UTF-8 region name"))?;
        let selector = selectors.map_or(-1, |s| i32::from_le_bytes(s[i]));
        regions.push((offset, size, name, selector));
        extents
            .entry(offset)
            .and_modify(|v| *v = (*v).max(size))
            .or_insert(size);
    }
    // Untagged modules may have a fingerprint starting with 02 00 00 00.
    // Retry the tagged layout only after the ordinary layout fails.
    let ins = match inner(metadata, start, h[2], false) {
        Err(_) if metadata.get(start..start + 4) == Some(&2u32.to_le_bytes()) => {
            inner(metadata, start, h[2], true)?
        }
        other => other?,
    };
    if let Some(expected) = expected {
        ensure!(
            expected.len() == 16,
            "expected fingerprint must contain 16 bytes"
        );
        ensure!(expected == ins.fingerprint, "inner fingerprint mismatch");
    }
    ensure!(
        ins.entries.len() == entries,
        "inner/outer entry count mismatch"
    );
    ensure!(
        ins.entries
            .iter()
            .zip(&counts)
            .all(|(e, &n)| e["fields"][0] == n),
        "inner/outer region count mismatch"
    );
    ensure!(
        ins.entries
            .iter()
            .flat_map(|e| e["regions"].as_array().into_iter().flatten())
            .filter_map(|r| r["name"].as_str())
            .eq(regions.iter().map(|r| r.2)),
        "inner/outer region names disagree"
    );

    let records = span(metadata, rel_offset, nrel * 40, "relocation table")?;
    ensure!(rel_offset.is_multiple_of(8), "misaligned relocation table");
    let mut relocations = Vec::new();
    for row in records.as_chunks::<40>().0 {
        let patch = wide(&row[..8]);
        let kind = word(&row[24..28]) as i32;
        let region_base = word(&row[28..32]);
        let target = word(&row[32..36]);
        let size = extents
            .get(&region_base)
            .context("relocation base has no region")?;
        ensure!(
            patch.is_multiple_of(16) && patch <= u64::from(*size) - 16,
            "relocation instruction outside region"
        );
        if kind < 0 {
            ensure!(
                (target as usize) < count,
                "logical relocation target outside module"
            );
        } else {
            ensure!(
                (target as usize) < code_len,
                "code relocation target outside module"
            );
        }
        relocations.push(json!({
            "patch_offset": patch, "addend": wide(&row[8..16]), "template": wide(&row[16..24]),
            "kind": kind, "region_base": region_base, "target": target, "tail": word(&row[36..])
        }));
    }
    let mut module = json!({
        "header": h, "fingerprint": ins.fingerprint, "entry_region_counts": counts,
        "native_module160_bytes": ins.native_stack, "module_fields": ins.fields, "outer_flag": h[base+4]
    });
    module["regions"] = Value::Array(regions.into_iter().map(|(offset,size,name,selector)| {
        json!({"offset": offset, "size": size, "name": name, "selector": selector})
    }).collect());
    module["entries"] = Value::Array(ins.entries);
    module["resources"] = Value::Array(ins.resources);
    module["relocations"] = Value::Array(relocations);
    Ok(module)
}

fn array<'a>(v: &'a Value, key: &str) -> Result<&'a [Value]> {
    v[key]
        .as_array()
        .map(Vec::as_slice)
        .with_context(|| format!("missing RT {key}"))
}

fn number(v: &Value) -> Result<u64> {
    v.as_u64().context("invalid unsigned RT field")
}

fn names_unique(records: &[Value]) -> bool {
    let mut names = HashSet::new();
    records.iter().all(|r| names.insert(r["name"].as_str()))
}

/// The result uses indices into the caller's records to preserve object
/// identity. Compare only the recorded source words. No bytes are changed.
fn plan(
    module: &Value,
    code_len: usize,
    ids: &[u32],
    expected: Option<&[u8]>,
    read_word: impl Fn(usize, usize) -> Result<u64>,
) -> Result<Value> {
    let regions = array(module, "regions")?;
    ensure!(
        ids.len() == regions.len(),
        "logical ID count differs from region count"
    );
    ensure!(
        ids.iter().all(|id| (1..0x8000).contains(id)),
        "logical ID outside positive signed16 domain"
    );
    ensure!(
        ids.iter().collect::<HashSet<_>>().len() == ids.len(),
        "duplicate logical IDs"
    );
    if let Some(expected) = expected {
        ensure!(
            expected.len() == 16 && module["fingerprint"] == json!(expected),
            "link fingerprint mismatch"
        );
    }
    ensure!(
        matches!(module["outer_flag"].as_u64(), Some(0 | 1)),
        "unsupported outer metadata flag"
    );
    ensure!(
        module["module_fields"] == json!([0, 3, 7]),
        "unsupported executable module fields"
    );
    ensure!(
        regions.iter().all(|r| r["selector"] == -1),
        "unsupported internal region selector"
    );
    ensure!(
        array(module, "entries")?
            .iter()
            .all(|e| matches!(e["fields"][8].as_u64(), Some(0 | 5 | 7 | 8))),
        "unsupported executable entry kind"
    );
    let resources = array(module, "resources")?;
    ensure!(
        resources.iter().all(|r| r["kind"] == 3),
        "unsupported executable resource kind"
    );
    for resource in resources {
        let data = &resource["data"];
        let length = number(&data[1])?
            .checked_sub(number(&data[0])?)
            .context("invalid RT data span")?;
        ensure!(
            length <= number(&resource["size"])?,
            "resource initializer exceeds extent"
        );
    }
    ensure!(names_unique(resources), "duplicate resource symbols");
    ensure!(names_unique(regions), "duplicate region symbols");
    let mut extents = regions
        .iter()
        .map(|r| {
            let start = number(&r["offset"])?;
            let end = start
                .checked_add(number(&r["size"])?)
                .context("region extent overflows u64")?;
            Ok((start, end))
        })
        .collect::<Result<Vec<_>>>()?;
    extents.sort_by_key(|&(start, _)| start);
    ensure!(
        extents.windows(2).all(|p| p[0].1 <= p[1].0),
        "unsupported overlapping executable regions"
    );

    let mut linked = Vec::new();
    let mut cursor: usize = 0;
    for (entry, count) in array(module, "entry_region_counts")?.iter().enumerate() {
        let count = number(count)? as usize;
        let part = ids
            .get(cursor..)
            .and_then(|rest| rest.get(..count))
            .filter(|part| !part.is_empty())
            .context("continuation IDs are not contiguous")?;
        for (j, &id) in part.iter().enumerate() {
            ensure!(
                id == part[0] + j as u32,
                "continuation IDs are not contiguous"
            );
            linked.push((id, entry, cursor + j));
        }
        cursor += count;
    }
    let end = extents.last().context("invalid outer region count")?.1;
    let mut logical = Vec::new();
    let mut rodata = Vec::new();
    let mut sites = HashSet::new();
    for (i, r) in array(module, "relocations")?.iter().enumerate() {
        let kind = r["kind"].as_i64().context("invalid RT relocation kind")?;
        let label = match kind {
            -56 => "logical",
            56 | 57 => "rodata",
            _ => bail!("unsupported executable relocation kind {kind}"),
        };
        ensure!(
            r["addend"] == 0 && r["tail"] == 0,
            "unsupported {label} MOV addend or trailing field"
        );
        let target = number(&r["target"])?;
        if kind != -56 {
            ensure!(
                (end..code_len as u64).contains(&target),
                "code relocation target outside trailing module rodata"
            );
        }
        let template = number(&r["template"])?;
        ensure!(
            template <= u32::MAX as u64 && matches!(template & 0xfff, 0x802 | 0x882),
            "unsupported {label} MOV template"
        );
        let site = number(&r["region_base"])?
            .checked_add(number(&r["patch_offset"])?)
            .context("relocation instruction outside input")? as usize;
        ensure!(
            read_word(i, site)? == template,
            "{label} MOV template disagrees with original instruction"
        );
        ensure!(sites.insert(site), "duplicate relocation instruction");
        if kind == -56 {
            logical.push((
                i,
                *ids.get(target as usize)
                    .context("logical relocation target outside module")?,
            ));
        } else {
            rodata.push((i, kind == 57));
        }
    }
    Ok(json!({"regions": linked, "relocations": logical, "rodata_relocations": rodata}))
}

/// Direct library callers already have a borrowed code slice.
pub(crate) fn make_link_plan(
    module: &Value,
    code: &[u8],
    ids: &[u32],
    expected: Option<&[u8]>,
) -> Result<Value> {
    plan(module, code.len(), ids, expected, |_, site| {
        Ok(wide(span(code, site, 8, "relocation instruction")?))
    })
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    let expected = fields["expected"].as_str().map(unhex).transpose()?;
    let code_len = number(&fields["code_len"])? as usize;
    match action {
        "parse_module" => {
            let metadata = unhex(fields["metadata"].as_str().context("missing RT metadata")?)?;
            parse_module(&metadata, code_len, expected.as_deref())
        }
        "make_link_plan" => {
            let ids: Vec<_> = array(fields, "ids")?
                .iter()
                .map(|value| {
                    value
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or_default()
                })
                .collect();
            plan(
                &fields["module"],
                code_len,
                &ids,
                expected.as_deref(),
                |i, _| number(&fields["source_words"][i]),
            )
        }
        _ => bail!("unknown RT metadata operation {action}"),
    }
}
