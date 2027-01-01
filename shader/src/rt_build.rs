//! Deterministic, immutable NVN2 ray-tracing library planning. Input code is
//! copied verbatim at 256-byte boundaries. Relocations describe translator
//! references, never edits to the supplied code.
use crate::rt::{make_link_plan, parse_module, unhex};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

const MEMORY_LIMIT: u64 = 0x10000;
const ALIGN: usize = 256;

fn key(value: &Value) -> Result<u64> {
    if let Some(key) = value.as_u64() {
        return Ok(key);
    }
    if let Some(text) = value.as_str()
        && text.len() == 16
        && text.bytes().all(|v| v.is_ascii_hexdigit())
    {
        return Ok(u64::from_str_radix(text, 16)?);
    }
    bail!("RT key must be a u64 or sixteen hex digits")
}

#[derive(Clone, Copy)]
struct Record<'a> {
    index: usize,
    control: &'a str,
    code: &'a str,
}

// Snapshot each mutable input at the Python boundary. Compare the canonical
// byte spellings before decoding so repeated references only need one parse.
fn records(rows: &Value) -> Result<BTreeMap<u64, Record<'_>>> {
    let mut unique = BTreeMap::new();
    for (index, row) in rows
        .as_array()
        .context("Missing RT records")?
        .iter()
        .enumerate()
    {
        ensure!(row.is_array(), "RT record needs key, control and code");
        let key = key(&row[0])?;
        let control = row[1].as_str().context("RT control must contain bytes")?;
        let code = row[2].as_str().context("RT code must contain bytes")?;
        let record = Record {
            index,
            control,
            code,
        };
        let old = unique.entry(key).or_insert(record);
        ensure!(
            old.control == control && old.code == code,
            "conflicting RT records for key {key:016x}"
        );
    }
    ensure!(!unique.is_empty(), "RT library has no modules");
    Ok(unique)
}

fn metadata(control: &[u8], code_len: usize) -> Result<std::ops::Range<usize>> {
    ensure!(control.len() >= 0x68, "truncated RT control header");
    let word = |i: usize| u32::from_le_bytes(control[i..i + 4].try_into().unwrap()) as usize;
    ensure!(
        word(0) == 0x98761234 && word(4) == 0xc9,
        "unsupported RT control schema"
    );
    ensure!(control[0x56] == 8, "RT control is not stage 8");
    let (size, offset) = (word(0x5c), word(0x60));
    ensure!(
        size > 0
            && offset >= 0x68
            && offset.is_multiple_of(8)
            && offset <= control.len()
            && size <= control.len() - offset,
        "RT metadata extent outside control"
    );
    ensure!(
        word(0x64) == code_len && word(0x44) == code_len,
        "RT control code size disagrees with code bytes"
    );
    Ok(offset..offset + size)
}

fn digest(data: &[u8]) -> String {
    use std::fmt::Write;
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(data) {
        write!(digest, "{byte:02x}").unwrap();
    }
    digest
}

#[derive(Default)]
struct Memory {
    raygen: Option<u64>,
    callback: u64,
    stack: u64,
}

impl Memory {
    fn observe(&mut self, kind: u64, frame: u64, stack: u64) {
        if kind == 0 {
            self.raygen = Some(self.raygen.unwrap_or(0).max(frame));
        } else {
            self.callback = self.callback.max(frame);
        }
        self.stack = self.stack.max(stack);
    }

    fn finish(&self, target_count: usize) -> Result<(u64, u64)> {
        let raygen = self
            .raygen
            .context("RT library has no ray-generation entry")?;
        ensure!(target_count <= 2048, "RT rodata target count exceeds limit");
        let arena = (raygen + self.callback).max(32).next_multiple_of(32);
        let stack = self.stack.next_multiple_of(32);
        ensure!(
            arena + stack <= MEMORY_LIMIT,
            "RT continuation arena exceeds 64 KiB"
        );
        Ok((arena + stack, stack))
    }
}

fn integer(v: &Value) -> Result<u64> {
    v.as_u64().context("Invalid RT field")
}
fn array(v: &Value) -> Result<&[Value]> {
    v.as_array().map(Vec::as_slice).context("Invalid RT table")
}

fn fingerprint(module: &Value) -> Result<[u8; 16]> {
    Ok(serde_json::from_value(module["fingerprint"].clone())?)
}

// Grouping deliberately stops after parsing. Stack, layout and executable
// restrictions apply to a job, so a bad job cannot discard unrelated groups.
fn group(records: BTreeMap<u64, Record<'_>>) -> Result<Value> {
    let mut groups = BTreeMap::<[u8; 16], Vec<(u64, usize)>>::new();
    let mut invalid = Vec::new();
    for (key, record) in records {
        let control = unhex(record.control)?;
        let bytes = record.code.len() / 2;
        let parsed = metadata(&control, bytes)
            .and_then(|extent| parse_module(&control[extent], bytes, None));
        match parsed {
            Ok(module) => groups
                .entry(fingerprint(&module)?)
                .or_default()
                .push((key, record.index)),
            Err(error) => invalid.push((key, error.to_string())),
        }
    }
    Ok(json!([groups.into_iter().collect::<Vec<_>>(), invalid]))
}

struct Entry {
    kind: u64,
    stack: u64,
    frame: u64,
    count: usize,
}

fn inspect(module: &Value) -> Result<Vec<Entry>> {
    let native = integer(&module["native_module160_bytes"])?;
    let entries = array(&module["entries"])?
        .iter()
        .map(|e| {
            let f = &e["fields"];
            Ok(Entry {
                kind: integer(&f[8])?,
                stack: integer(&f[1])?,
                frame: integer(&f[2])?,
                count: array(&e["regions"])?.len(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        native <= MEMORY_LIMIT && entries.iter().all(|e| e.stack <= MEMORY_LIMIT),
        "RT native stack requirement exceeds 64 KiB"
    );
    ensure!(
        entries.iter().all(|e| e.kind == 0 || e.count == 1),
        "unsupported non-raygen continuation regions"
    );
    ensure!(
        entries.iter().all(|e| e.frame <= MEMORY_LIMIT),
        "RT continuation frame exceeds 64 KiB"
    );
    Ok(entries)
}

// Keep all opaque initializer bytes and fields in the comparison. An absent
// initializer must stay empty, even for a nonzero declared extent.
#[derive(PartialEq)]
struct Resource {
    name: String,
    kind: u64,
    size: u64,
    alignment: u64,
    offset: u64,
    data: Vec<u8>,
    fields: [u64; 3],
}

fn layout(rows: &Value, metadata: Option<&[u8]>) -> Result<Vec<Resource>> {
    let mut resources = Vec::new();
    for r in array(rows)? {
        let data = if let Some(bytes) = metadata {
            // The shared parser retains byte ranges into the original metadata.
            let start = integer(&r["data"][0])? as usize;
            let end = integer(&r["data"][1])? as usize;
            bytes
                .get(start..end)
                .context("Invalid RT initializer")?
                .to_vec()
        } else {
            serde_json::from_value(r["data"].clone())?
        };
        resources.push(Resource {
            name: r["name"].as_str().context("Invalid RT symbol")?.to_owned(),
            kind: integer(&r["kind"])?,
            size: integer(&r["size"])?,
            alignment: integer(&r["alignment"])?,
            offset: integer(&r["offset"])?,
            data,
            fields: serde_json::from_value(r["fields"].clone())?,
        });
    }
    resources.sort_by(|a, b| (a.offset, &a.name).cmp(&(b.offset, &b.name)));
    let size = |name: &str| match name {
        "coreParams" => Some(0x140),
        "descriptorBaseArray" => Some(0x1430),
        _ => None,
    };
    ensure!(
        resources.iter().all(|r| size(&r.name).is_some())
            && ["coreParams", "descriptorBaseArray"]
                .iter()
                .all(|name| resources.iter().any(|r| r.name == *name)),
        "unsupported or missing RT resource symbols"
    );
    ensure!(
        resources
            .iter()
            .all(|r| r.kind == 3 && Some(r.size) == size(&r.name)),
        "unsupported named RT resource extent or kind"
    );
    ensure!(
        resources.windows(2).all(|pair| pair[0]
            .offset
            .checked_add(pair[0].size)
            .is_some_and(|end| end <= pair[1].offset)),
        "RT resource extents overlap"
    );
    Ok(resources)
}

fn resource_rows(resources: &[Resource]) -> Value {
    Value::Array(
        resources
            .iter()
            .map(|r| {
                json!([
                    r.name,
                    r.kind,
                    r.size,
                    r.alignment,
                    r.offset,
                    r.data,
                    r.fields
                ])
            })
            .collect(),
    )
}

#[derive(Default)]
struct Moves {
    logical: Vec<(u64, u64, u64)>,
    targets: Vec<(u64, u64)>,
    indices: HashMap<(u64, u64), usize>,
    rodata: Vec<(u64, u64, usize, bool)>,
}

impl Moves {
    fn append(&mut self, key: u64, base: u64, module: &Value, plan: &Value) -> Result<()> {
        let relocations = array(&module["relocations"])?;
        let site = |row: &Value| -> Result<_> {
            let r = relocations
                .get(integer(&row[0])? as usize)
                .context("Missing RT relocation")?;
            let address = base + integer(&r["region_base"])? + integer(&r["patch_offset"])?;
            Ok((address, integer(&r["template"])?, integer(&r["target"])?))
        };
        for row in array(&plan["relocations"])? {
            let (address, template, _) = site(row)?;
            self.logical.push((address, template, integer(&row[1])?));
        }
        for row in array(&plan["rodata_relocations"])? {
            let (address, template, target) = site(row)?;
            // Target identity includes the owning module. Number on first
            // use, before sorting the individual moves by address.
            let idx = self.indices.entry((key, target)).or_insert_with(|| {
                self.targets.push((key, target));
                self.targets.len() - 1
            });
            self.rodata.push((
                address,
                template,
                *idx,
                row[1].as_bool().context("Invalid RT half")?,
            ));
        }
        Ok(())
    }
}

fn job(records: BTreeMap<u64, Record<'_>>) -> Result<Value> {
    let mut length = 0usize;
    let mut parts = Vec::with_capacity(records.len());
    let mut modules = Vec::with_capacity(records.len());
    let mut moves = Moves::default();
    let mut common = None;
    let mut expected = None;
    let mut memory = Memory::default();
    let mut next_id = 1u32;
    for (key, record) in records {
        let control = unhex(record.control)?;
        let code = unhex(record.code)?;
        let meta = &control[metadata(&control, code.len())?];
        let module = parse_module(meta, code.len(), None)?;
        let entries = inspect(&module)?;
        let regions = array(&module["regions"])?;
        ensure!(
            regions.len() <= (0x8000 - next_id) as usize,
            "RT library exceeds positive signed16 logical IDs"
        );
        let end = next_id + regions.len() as u32;
        let ids = (next_id..end).collect::<Vec<_>>();
        if expected.is_none() {
            expected = Some(fingerprint(&module)?);
        }
        let plan = make_link_plan(
            &module,
            &code,
            &ids,
            expected.as_ref().map(|fp| fp.as_slice()),
        )?;
        let current = layout(&module["resources"], Some(meta))?;
        if let Some(layout) = &common {
            ensure!(
                layout == &current,
                "RT modules disagree on named resource layout"
            );
        } else {
            common = Some(current);
        }
        let address = length.next_multiple_of(ALIGN);
        length = address
            .checked_add(code.len())
            .context("RT linked code extent overflows u64")?;
        parts.push((address, record.code));

        let mut owners = vec![None; entries.len()];
        let mut linked = Vec::with_capacity(regions.len());
        for region in array(&plan["regions"])? {
            let id = integer(&region[0])?;
            let ei = integer(&region[1])? as usize;
            let ri = integer(&region[2])? as usize;
            let entry = entries.get(ei).context("Missing RT entry")?;
            let owner = *owners[ei].get_or_insert(id);
            let offset = integer(&regions.get(ri).context("Missing RT region")?["offset"])?;
            linked.push((
                address as u64 + offset,
                id,
                owner,
                entry.kind,
                entry.frame,
                ei,
                ri,
            ));
        }
        let native = integer(&module["native_module160_bytes"])?;
        for entry in entries {
            memory.observe(entry.kind, entry.frame, entry.stack + native);
        }
        modules.push((
            key,
            address,
            code.len(),
            digest(&control),
            digest(meta),
            digest(&code),
            linked,
        ));
        moves.append(key, address as u64, &module, &plan)?;
        next_id = end;
    }
    let (total, stack) = memory.finish(moves.targets.len())?;
    moves.logical.sort_by_key(|m| m.0);
    moves.rodata.sort_by_key(|m| m.0);
    // Wait for validation to finish before allocating the aligned image.
    // Reuse each record's hex spelling and move the single string to JSON.
    let mut image = String::with_capacity(length * 2);
    for (address, code) in parts {
        image.extend(std::iter::repeat_n('0', address * 2 - image.len()));
        image.push_str(code);
    }
    Ok(Value::Array(vec![
        Value::String(image),
        json!(modules),
        json!(moves.logical),
        resource_rows(common.as_deref().context("Missing RT resources")?),
        json!(expected),
        total.into(),
        stack.into(),
        json!(moves.targets),
        json!(moves.rodata),
    ]))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "group" => group(records(&fields["records"])?),
        "job" => job(records(&fields["records"])?),
        "key" => Ok(key(&fields["key"])?.into()),
        "dedupe" => {
            let mut indices = records(&fields["records"])?
                .into_iter()
                .map(|(key, r)| (key, r.index))
                .collect::<Vec<_>>();
            indices.sort_by_key(|row| row.1);
            Ok(json!(indices))
        }
        "record" => {
            let control = unhex(fields["control"].as_str().context("Missing RT control")?)?;
            let code_len = integer(&fields["size"])? as usize;
            let span = metadata(&control, code_len)?;
            if fields["checked"] == true {
                inspect(&parse_module(&control[span.clone()], code_len, None)?)?;
            }
            Ok(json!([span.start, span.end]))
        }
        "layout" => Ok(resource_rows(&layout(&fields["resources"], None)?)),
        _ => bail!("Unknown RT library action {action}"),
    }
}
