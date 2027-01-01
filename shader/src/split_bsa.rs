//! BSA v105, PPKG v2 and BPAK shader archives, adapted from nxnative's
//! shader_split.py (MIT). The index pass returns only selected compressed
//! spans or uncompressed shader members, never the surrounding resources.
use crate::split_binary::{COMPUTE, CTL, GFX, Sections, check_rt, pointer, span, stage, word};
use anyhow::{Context, Result, bail, ensure};
use memchr::{memchr_iter, memmem};
use serde_json::{Value, json};

const BPAK: &[u8; 16] = b"BPAK\x01\0\0\0\x02\0\0\0\x01\0\0\0";

fn suffix(name: &[u8], ext: &[u8]) -> bool {
    name.len() >= ext.len() && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext)
}

// Directory offsets include the size of the filename table. The names
// themselves are contiguous and may have zero padding after the final one.
fn bsa(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d, 0, 36, label)?;
    let [index, flags, dirs, files, dir_size, names_size] =
        [8, 12, 16, 20, 24, 28].map(|p| word(d, p));
    if flags & 3 != 3 {
        return Ok(());
    }
    let dirs_end = index + 24 * dirs;
    let names_at = dirs_end + dirs + dir_size + 16 * files;
    let data_at = names_at + names_size;
    ensure!(
        index >= 36 && data_at <= d.len(),
        "{label}: BSA index outside the archive"
    );
    let bytes = &d[names_at..data_at];
    let mut names = Vec::new();
    let mut pos = 0;
    for end in memchr_iter(0, bytes).take(files) {
        ensure!(pos < end, "{label}: invalid BSA filename table");
        names.push(&bytes[pos..end]);
        pos = end + 1;
    }
    ensure!(
        names.len() == files && bytes[pos..].iter().all(|&x| x == 0),
        "{label}: invalid BSA filename table"
    );
    let mut file = 0;
    for row in d[index..dirs_end].as_chunks::<24>().0 {
        let count = word(row, 8);
        let folder = (pointer(row, 16) as usize).saturating_sub(names_size);
        ensure!(
            (dirs_end..names_at).contains(&folder),
            "{label}: BSA directory outside the folder table"
        );
        let records = folder + 1 + usize::from(d[folder]);
        ensure!(
            records + 16 * count <= names_at && file + count <= files,
            "{label}: BSA file records outside the index"
        );
        for (i, &name) in names[file..file + count].iter().enumerate() {
            if !suffix(name, b".fxp") {
                continue;
            }
            let source = format!("{label}/{}", String::from_utf8_lossy(name));
            let row = records + 16 * i;
            let size = word(d, row + 8);
            let compressed = (size & (1 << 30) != 0) != (flags & 4 != 0);
            let stored = size & ((1 << 30) - 1);
            let mut at = word(d, row + 12);
            let end = at + stored;
            ensure!(
                at >= data_at && stored > 0 && end <= d.len(),
                "{source}: BSA member outside the archive"
            );
            if flags & 0x100 != 0 {
                let skip = 1 + usize::from(d[at]);
                ensure!(
                    skip <= stored,
                    "{source}: -{:#x} bytes at {skip:#x} lie outside the {stored:#x} bytes there are",
                    skip - stored
                );
                at += skip;
            }
            let raw = if compressed {
                span(&d[at..end], 0, 4, &source)?;
                let n = word(d, at);
                at += 4;
                Some(n)
            } else {
                None
            };
            rows.push(json!([source, at, end - at, raw]));
        }
        file += count;
    }
    ensure!(
        file == files,
        "{label}: BSA folder counts do not match the filename table"
    );
    Ok(())
}

// Lengths in the index exclude the PKGB marker. Codec zero stores the
// member as-is. Codec two wraps the contents in a single LZ4 frame.
fn ppkg(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d.get(8..).unwrap_or_default(), 0, 8, label)?;
    let (count, size) = (word(d, 8), word(d, 12));
    let index_end = 0x30 + size;
    ensure!(
        index_end <= d.len() && count <= size / 84,
        "{label}: invalid PPKG index bounds"
    );
    let index = &d[0x30..index_end];
    let mut pos = 0;
    for _ in 0..count {
        span(index, pos as u128, 4, label)?;
        let len = word(index, pos);
        pos += 4;
        span(index, pos as u128, len, label)?;
        let name = &index[pos..pos + len];
        pos += len;
        span(index, pos as u128, 80, label)?;
        let entry = &index[pos..pos + 80];
        pos += 80;
        if !suffix(name, b".pfx") {
            continue;
        }
        let source = format!(
            "{label}/{}",
            String::from_utf8_lossy(name).replace('\\', "/")
        );
        let (offset, stored, raw) = (pointer(entry, 4), pointer(entry, 20), pointer(entry, 28));
        ensure!(
            offset >= index_end as u128 && offset + 4 + stored <= d.len() as u128,
            "{source}: PPKG member exceeds archive bounds"
        );
        let at = offset as usize;
        ensure!(
            &d[at..at + 4] == b"PKGB",
            "{source}: missing PPKG member marker"
        );
        let decoded = match word(entry, 36) {
            0 => {
                ensure!(
                    stored == raw,
                    "{source}: PPKG member length does not match its index"
                );
                None
            }
            2 => Some(raw as usize),
            other => bail!("{source}: unsupported PPKG codec {other}"),
        };
        rows.push(json!([source, at + 4, stored as usize, decoded]));
    }
    ensure!(
        pos == index.len(),
        "{label}: PPKG entry count does not match its index length"
    );
    Ok(())
}

fn bpak(d: &[u8], label: &str, rows: &mut Vec<Value>) -> Result<()> {
    span(d, 16, 8, label)?;
    let (count, size) = (word(d, 16), word(d, 20));
    ensure!(
        d.starts_with(BPAK) && 24 + size <= d.len() && (1..=size / 30).contains(&count),
        "{label}: invalid BPAK shader archive header or index bounds"
    );
    let start = d.len() - size;
    let index = &d[start..];
    let mut pos = 0;
    for _ in 0..count {
        span(index, pos as u128, 5, label)?;
        let len = word(index, pos + 1);
        ensure!(
            index[pos] == 0 && len > 0,
            "{label}: invalid BPAK shader member name at index offset {pos:#x}"
        );
        pos += 5;
        span(index, pos as u128, len, label)?;
        let source = format!(
            "{label}#BPAK@{}",
            String::from_utf8_lossy(&index[pos..pos + len])
        );
        pos += len;
        span(index, pos as u128, 24, &source)?;
        let (raw, stored) = (word(index, pos), word(index, pos + 4));
        let offset = 24 + pointer(index, pos + 16);
        pos += 24;
        ensure!(
            stored > 0
                && offset + stored as u128 <= start as u128
                && (16..=255 * stored).contains(&raw),
            "{source}: invalid BPAK shader member range or length"
        );
        rows.push(json!([source, offset as usize, stored, raw]));
    }
    ensure!(
        pos == index.len(),
        "{label}: BPAK entry count does not match its index length"
    );
    Ok(())
}

fn program(d: &[u8], p: Sections, name: String, stage_id: Option<usize>) -> Result<Value> {
    let code = &d[p.code..p.code + p.nk];
    let st = stage(&d[p.ctl..p.ctl + p.nc], code, true)
        .filter(|_| code.starts_with(GFX) || code.starts_with(COMPUTE));
    let st = if let Some(id) = stage_id {
        st.filter(|&st| ["vs", "ps", "gs", "hs", "ds", "cs"].get(id) == Some(&st))
            .with_context(|| format!("{name}: invalid SBC shader stage {id}"))?
    } else {
        st.with_context(|| format!("{name}: invalid NVN code area"))?
    };
    if st == "rt" {
        check_rt(&d[p.ctl..p.ctl + p.nc], p.nk, &name)?;
    }
    p.check(d, st, &name)?;
    Ok(p.row(name, st))
}

fn pfx(d: &[u8], label: &str) -> Result<Value> {
    ensure!(
        d.starts_with(b"UNDEFINDENDI"),
        "{label}: missing PFX header"
    );
    let mut rows = Vec::new();
    for ctl in memmem::find_iter(d, CTL) {
        let source = format!("{label}#PFX@{ctl:#x}");
        span(d, ctl as u128, 0x880, &source)?;
        let nk = word(d, ctl + 0x704);
        let code = ctl.checked_sub(nk).with_context(|| {
            format!(
                "{source}: {nk:#x} bytes at -{:#x} lie outside the {:#x} bytes there are",
                nk - ctl,
                d.len()
            )
        })?;
        rows.push(program(
            d,
            Sections {
                ctl,
                nc: 0x880,
                code,
                nk,
            },
            source,
            None,
        )?);
    }
    Ok(Value::Array(rows))
}

fn sbc(d: &[u8], label: &str, raw: usize) -> Result<Value> {
    span(d, 0, 12, label)?;
    let (stage, nc, nk) = (word(d, 0), word(d, 4), word(d, 8));
    ensure!(
        d.len() == raw && 16 + nk + nc == raw,
        "{label}: invalid SBC member length"
    );
    let p = Sections {
        ctl: 16 + nk,
        nc,
        code: 16,
        nk,
    };
    Ok(Value::Array(vec![program(
        d,
        p,
        label.to_owned(),
        Some(stage),
    )?]))
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"]
        .as_str()
        .context("Missing effect archive label")?;
    let mut rows = Vec::new();
    let status = match fields["op"].as_str() {
        Some("pfx") => return Ok((pfx(d, label)?, Vec::new())),
        Some("sbc") => {
            let raw = fields["raw"].as_u64().context("Missing SBC length")? as usize;
            return Ok((sbc(d, label, raw)?, Vec::new()));
        }
        Some("bsa") => bsa(d, label, &mut rows),
        Some("ppkg") => ppkg(d, label, &mut rows),
        Some("bpak") => bpak(d, label, &mut rows),
        _ => bail!("Unknown shader archive reader"),
    };
    // A decode error in an earlier member takes precedence over a damaged
    // later index row. Return the verified prefix before raising its error.
    let error = json!(status.err().map(|e| e.to_string()));
    Ok((Value::Array(vec![Value::Array(rows), error]), Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(d: &mut [u8], p: usize, n: u32) {
        d[p..p + 4].copy_from_slice(&n.to_le_bytes());
    }

    #[test]
    fn pfx_and_sbc_keep_code_and_control_ranges() {
        let stages = [0x61, 0x1462, 0x1061, 0x861, 0xc61, 0];
        for i in 0..256 {
            let id = i % stages.len();
            let nk = 0x34 + i;
            let mut record = vec![0; 16 + nk + 0x880];
            let ctl = 16 + nk;
            set(&mut record, 0, id as u32);
            set(&mut record, 4, 0x880);
            set(&mut record, 8, nk as u32);
            record[16..20].copy_from_slice(if id == 5 { COMPUTE } else { GFX });
            set(&mut record, 16 + 0x30, stages[id]);
            record[ctl..ctl + 4].copy_from_slice(CTL);
            set(&mut record, ctl + 0x704, nk as u32);
            let member = sbc(&record, "member", record.len()).unwrap();
            assert_eq!(member[0][2], ctl);
            assert_eq!(member[0][5], nk);
            set(&mut record, 0, 6);
            assert!(sbc(&record, "member", record.len()).is_err());
            record[..12].copy_from_slice(b"UNDEFINDENDI");
            let effect = pfx(&record, "effect").unwrap();
            assert_eq!(member[0][1], effect[0][1]);
            set(&mut record, ctl + 0x704, u32::MAX);
            assert!(
                pfx(&record, "effect")
                    .unwrap_err()
                    .to_string()
                    .contains("bytes at -0x")
            );
        }
    }

    #[test]
    fn oversized_indexes_never_allocate_from_untrusted_counts() {
        for n in 0..256 {
            let mut data = vec![0xff; n];
            let mut rows = Vec::new();
            assert!(bsa(&data, "bsa", &mut rows).is_err());
            assert!(ppkg(&data, "ppkg", &mut rows).is_err());
            if n >= 16 {
                data[..16].copy_from_slice(BPAK);
            }
            assert!(bpak(&data, "bpak", &mut rows).is_err());
            assert!(rows.is_empty());
        }
    }

    #[test]
    fn bpak_relative_member_offsets_cannot_wrap_to_the_header() {
        let mut bytes = vec![0; 24 + 16 + 30];
        bytes[..16].copy_from_slice(BPAK);
        set(&mut bytes, 16, 1);
        set(&mut bytes, 20, 30);
        set(&mut bytes, 41, 1);
        bytes[45] = b'a';
        set(&mut bytes, 46, 16);
        set(&mut bytes, 50, 16);
        let mut rows = Vec::new();
        bpak(&bytes, "pack", &mut rows).unwrap();
        assert_eq!(rows, vec![json!(["pack#BPAK@a", 24, 16, 16])]);
        bytes[62..].fill(0xff);
        rows.clear();
        assert!(bpak(&bytes, "pack", &mut rows).is_err());
        assert!(rows.is_empty());
    }
}
