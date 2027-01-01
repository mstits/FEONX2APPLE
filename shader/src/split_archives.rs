//! Index mapped VFS2/VFS3, GDAT and PAK2 archives. Return only shader
//! candidates, retaining ranges into the mapping. Decode one member at a
//! time so a large package never needs an archive-sized output buffer.
use crate::split_aplib::inflate;
use crate::split_binary::{pointer, span, word};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const GLSLC: &[u8; 4] = b"\x91\x68\x86\x19";
const SHADER_MAX: usize = 16 << 20;
const PACKAGE_MAX: usize = 128 << 20;

fn field(d: &[u8], pos: &mut usize, source: &str) -> Result<usize> {
    let n = word(d, span(d, *pos as u128, 4, source)?);
    *pos += 4;
    Ok(n)
}

fn names<'a>(
    d: &'a [u8],
    pos: &mut usize,
    label: &str,
    kind: &str,
    expected: usize,
) -> Result<Vec<&'a [u8]>> {
    let n = field(d, pos, &format!("{label} VFS2 {kind} name count"))?;
    ensure!(
        n == expected,
        "{label}: VFS2 {kind} name count {n} does not match {kind} count {expected}"
    );
    let mut list = Vec::new();
    for i in 0..n {
        let len = field(d, pos, &format!("{label} VFS2 {kind} name #{i} length"))?;
        ensure!(
            len <= d.len() - *pos,
            "{label}: VFS2 {kind} name #{i} ({len:#x} bytes at {pos:#x}) lies outside the {:#x} bytes there are",
            d.len()
        );
        list.push(&d[*pos..*pos + len]);
        *pos += len;
    }
    Ok(list)
}

fn directory(idx: usize, dirs: &[&[u8]], parents: &[i32], label: &str) -> Result<String> {
    let mut parts = Vec::new();
    let mut seen = HashSet::new();
    let mut current = idx as i32;
    while current >= 0 {
        ensure!(
            seen.insert(current),
            "{label}: VFS2 directory parent cycle at {current}"
        );
        let name = dirs[current as usize];
        if !name.is_empty() {
            parts.push(String::from_utf8_lossy(name));
        }
        current = parents[current as usize];
    }
    parts.reverse();
    Ok(parts.join("/"))
}

fn vfs(d: &[u8], label: &str, assets: &mut Vec<Value>) -> Result<()> {
    let v3 = d.starts_with(b"VFS3");
    let start = if v3 { 8 } else { 4 };
    let len = d.len();
    ensure!(
        len >= start + 12 && (v3 || d.starts_with(b"VFS2")),
        "{label}: truncated VFS2 header ({len} bytes)"
    );
    let align = if v3 { word(d, 4) } else { 1 };
    ensure!(
        matches!(align, 1 | 16 | 32),
        "{label}: invalid VFS alignment {align}"
    );
    let ndir = word(d, start);
    ensure!(
        ndir <= (len - start - 12) / 20,
        "{label}: VFS2 directory table ({ndir} entries) lies outside the {len:#x} bytes there are"
    );
    let files = start + 8 + ndir * 20;
    let nfile = word(d, files - 4);
    ensure!(
        nfile <= (len - files - 4) / 24,
        "{label}: VFS2 file table ({nfile} entries) lies outside the {len:#x} bytes there are"
    );

    // A VFS3 with 40-byte rows has a 64-bit pointer to a table repeating
    // the file count. The earlier layout still has 24-byte rows.
    let wide_at = files + nfile * 40;
    let wide = v3 && wide_at + 8 <= len && {
        let ptr = pointer(d, wide_at) as usize;
        (wide_at + 8..=len - 4).contains(&ptr) && word(d, ptr) == nfile
    };
    let (stride, after, table) = if wide {
        (40, wide_at + 8, pointer(d, wide_at) as usize)
    } else {
        let at = files + nfile * 24;
        (24, at + 4, word(d, at))
    };
    let begin = after.next_multiple_of(align);
    ensure!(
        table == 0 || (begin..=len).contains(&table),
        "{label}: VFS2 name table offset {table:#x} lies outside [{begin:#x}, {len:#x}]"
    );
    let end = if table == 0 { len } else { table };
    let mut parents = Vec::new();
    for i in 0..ndir {
        let parent = word(d, start + 12 + i * 20) as i32;
        ensure!(
            parent == -1 || (parent as usize) < ndir,
            "{label}: VFS2 directory {i} has out-of-range parent {parent}"
        );
        parents.push(parent);
    }
    let mut paths = HashMap::new();
    let manifest = if table != 0 {
        let mut pos = table;
        Some((
            names(d, &mut pos, label, "file", nfile)?,
            names(d, &mut pos, label, "directory", ndir)?,
        ))
    } else {
        None
    };
    for i in 0..nfile {
        let at = files + i * stride;
        let (off, size, raw, flags, dir) = if wide {
            (
                pointer(d, at) as usize,
                pointer(d, at + 8) as usize,
                pointer(d, at + 16) as usize,
                word(d, at + 32),
                word(d, at + 36),
            )
        } else {
            (
                word(d, at + 16),
                word(d, at + 20),
                0,
                word(d, at + 8),
                word(d, at + 12),
            )
        };
        ensure!(
            ndir == 0 || dir < ndir,
            "{label}: VFS2 entry #{i} names directory {dir} of {ndir}"
        );
        let name = if let Some((files, dirs)) = &manifest {
            let name = String::from_utf8_lossy(files[i]);
            let path = if ndir == 0 {
                ""
            } else {
                if let std::collections::hash_map::Entry::Vacant(e) = paths.entry(dir) {
                    e.insert(directory(dir, dirs, &parents, label)?);
                }
                paths[&dir].as_str()
            };
            if path.is_empty() {
                name.into_owned()
            } else {
                format!("{path}/{name}")
            }
        } else {
            format!("#{i}")
        };
        let available = end as i128 - begin as i128;
        if (off as i128 + size as i128) > available {
            let available = if available < 0 {
                format!("-{:#x}", -available)
            } else {
                format!("{available:#x}")
            };
            bail!(
                "{label}: VFS2 entry {name} ({size:#x} bytes at {off:#x}) lies outside the {available}-byte data section"
            );
        }
        let pos = begin + off;
        let data = &d[pos..pos + size];
        let mode = flags & 7;
        if wide {
            let lower = name.to_ascii_lowercase();
            if ![".vs", ".ps", ".gs", ".cs", ".cache"]
                .iter()
                .any(|ext| lower.ends_with(ext))
            {
                continue;
            }
            ensure!(
                (1..=PACKAGE_MAX).contains(&raw),
                "{label}/{name}: invalid VFS3 decoded length {raw}"
            );
            ensure!(
                mode == 3 || (mode == 0 && size == raw),
                "{label}/{name}: invalid VFS3 encoding {mode} or stored length {size}"
            );
            assets.push(json!([
                format!("{label}/{name}"),
                if mode == 3 { "zstd" } else { "raw" },
                pos,
                size,
                raw
            ]));
        } else if v3 {
            if name.ends_with(".pac") {
                assets.push(json!([format!("{label}/{name}"), "pack", pos, size, mode]));
            }
        } else {
            let (kind, expected) = match mode {
                0 | 1 => {
                    let magic = if mode == 0 { *GLSLC } else { GLSLC.map(|b| !b) };
                    if size < 0x48 || !data.starts_with(&magic) {
                        continue;
                    }
                    (if mode == 0 { "raw" } else { "inverse" }, 0)
                }
                2 => {
                    ensure!(
                        size >= 6,
                        "{label}: VFS2 compressed entry {name} is shorter than its 4-byte length and zlib header ({size} bytes)"
                    );
                    let mut head = Vec::new();
                    let input = &data[4..size.min(4100)];
                    if inflate(input, &mut head, 4).is_err() {
                        assets.push(json!([
                            format!("{label}: VFS2 entry {name} has an invalid zlib stream"),
                            "error",
                            pos + 4,
                            input.len(),
                            4
                        ]));
                        return Ok(());
                    }
                    if head != GLSLC {
                        continue;
                    }
                    let decoded = word(data, 0);
                    ensure!(
                        (0x761..=SHADER_MAX).contains(&decoded),
                        "{label}: VFS2 shader entry {name} declares {decoded:#x} inflated bytes (outside (0x760, {SHADER_MAX:#x}])"
                    );
                    ("vfs_z", decoded)
                }
                _ => bail!(
                    "{label}: VFS2 entry {name} uses unsupported encoding mode {mode} (flags {flags:#x})"
                ),
            };
            assets.push(json!([
                format!("{label}/{name}"),
                kind,
                pos,
                size,
                expected
            ]));
        }
    }
    Ok(())
}

fn gdat(d: &[u8], label: &str, assets: &mut Vec<Value>) -> Result<()> {
    ensure!(d.len() >= 8, "{label}: truncated GDAT index");
    let count = word(d, 4);
    let mut end = 8 + count * 8;
    ensure!(end <= d.len(), "{label}: truncated GDAT index");
    for row in d[8..end].as_chunks::<8>().0 {
        let off = word(row, 0);
        let size = word(row, 4);
        let source = format!("{label}#GDAT@{off:#x}");
        ensure!(
            off >= end && off + size <= d.len(),
            "{source}: invalid GDAT entry range"
        );
        end = off + size;
        let data = &d[off..end];
        if data.starts_with(GLSLC) {
            assets.push(json!([source, "raw", off, size, 0]));
        } else if matches!(data.get(..4), Some(b"\0kps" | b"\0bsv" | b"\0bsp")) {
            ensure!(
                size >= 144 && &data[128..132] == b"BILZ",
                "{source}: missing shader compression header"
            );
            let decoded = u32::from_be_bytes(data[132..136].try_into().unwrap()) as usize;
            let stored = u32::from_be_bytes(data[136..140].try_into().unwrap()) as usize;
            ensure!(
                stored <= size - 144 && decoded <= PACKAGE_MAX,
                "{source}: invalid shader package size"
            );
            assets.push(json!([source, "nvn", off + 144, stored, decoded]));
        }
    }
    Ok(())
}

fn head(data: &[u8], compressed: bool) -> Result<Vec<u8>> {
    if !compressed {
        return Ok(data[..data.len().min(0x24)].to_vec());
    }
    let mut prefix = Vec::new();
    inflate(data, &mut prefix, 0x24)?;
    Ok(prefix)
}

fn pak2(d: &[u8], label: &str, assets: &mut Vec<Value>) -> Result<()> {
    ensure!(d.len() >= 0x28, "{label}: truncated PAK2 header");
    let v = word(d, 4);
    ensure!(
        v == 0x10001,
        "{label}: unsupported PAK2 version {}.{}",
        v & 65535,
        v >> 16
    );
    let index = pointer(d, 16) as usize;
    ensure!(
        (0x28..=d.len()).contains(&index) && (d.len() - index) as u128 == pointer(d, 8) * 32,
        "{label}: PAK2 index does not fit the archive"
    );
    let mut end = 0x28;
    for row in d[index..].as_chunks::<32>().0 {
        let (off, stored, padded, decoded, mode) = (
            word(row, 8),
            word(row, 12),
            word(row, 16),
            word(row, 20),
            pointer(row, 24),
        );
        let source = format!("{label}#RSC0@{off:#x}");
        ensure!(
            off >= end && padded == stored.next_multiple_of(16) && off + padded <= index,
            "{source}: invalid PAK2 entry range"
        );
        end = off + padded;
        ensure!(
            (mode == 0 && stored == decoded) || mode == 1 << 56,
            "{source}: invalid PAK2 entry encoding {mode:#x}"
        );
        let Ok(header) = head(&d[off..off + stored], mode != 0) else {
            assets.push(json!([
                format!("{source}: invalid zlib entry"),
                "error",
                off,
                stored,
                0x24
            ]));
            return Ok(());
        };
        if !header.starts_with(b"RSC0") {
            continue;
        }
        span(&header, 4, 12, &source)?;
        let stored_body = word(&header, 4);
        let decoded_body = word(&header, 8);
        let compressed = word(&header, 12) & 1 != 0;
        if !compressed && header.get(0x20..) != Some(GLSLC) {
            continue;
        }
        ensure!(
            decoded == 0x20 + stored_body && (compressed || stored_body == decoded_body),
            "{source}: RSC0 payload does not fit its entry"
        );
        ensure!(
            stored.max(decoded).max(decoded_body) <= SHADER_MAX,
            "{source}: shader resource exceeds {SHADER_MAX:#x} bytes"
        );
        assets.push(json!([
            source,
            "rsc",
            off,
            stored,
            [
                if mode == 0 { None } else { Some(decoded) },
                compressed,
                decoded_body
            ]
        ]));
    }
    Ok(())
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing archive name")?;
    let op = fields["op"].as_str().context("Missing archive operation")?;
    let mut assets = Vec::new();
    let result = match op {
        "vfs" => vfs(data, label, &mut assets),
        "gdat" => gdat(data, label, &mut assets),
        "pak2" => pak2(data, label, &mut assets),
        "head" => {
            return Ok(match head(data, fields["compressed"] == true) {
                Ok(prefix) => (Value::Null, prefix),
                Err(_) => (json!(0x24), Vec::new()),
            });
        }
        "vfs_z" => {
            let decoded = fields["decoded"]
                .as_u64()
                .context("Missing decoded length")? as usize;
            ensure!(decoded <= SHADER_MAX, "{label}: invalid VFS2 shader length");
            let mut body = Vec::new();
            let Ok(consumed) = inflate(data, &mut body, decoded + 1) else {
                return Ok((json!(decoded + 1), Vec::new()));
            };
            if body.len() != decoded || consumed != Some(data.len()) {
                let eof = if consumed.is_some() { "True" } else { "False" };
                let trailing = data.len() - consumed.unwrap_or(data.len());
                bail!(
                    "{label} inflated to {} bytes (expected {decoded}, eof={eof}, trailing={trailing})",
                    body.len()
                );
            }
            return Ok((Value::Null, body));
        }
        _ => bail!("Unknown archive reader"),
    };
    // Dispatch earlier members before a later structural error: the shared
    // shader validators may reject one of those earlier members first.
    let error = result.err().map(|e| format!("{e:#}"));
    Ok((json!([assets, error]), Vec::new()))
}
