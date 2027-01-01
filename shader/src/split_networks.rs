//! Read both primitive shader layouts and packed or loose network shaders.
//! All returned spans are absolute within the input buffer. Each embedded
//! NDSR pack has its own relative label offsets and variation state.
use crate::split_binary::{CTL, Sections, nvn2, stage, word};
use anyhow::{Context, Result, bail};
use memchr::memmem;
use serde_json::{Value, json};

fn pair(d: &[u8], ampere: bool) -> Option<Vec<Value>> {
    if d.len() < 16 {
        return None;
    }
    let [vc, pc, vk, pk] = [0, 4, 8, 12].map(|at| word(d, at));
    if !(ampere || vc == 16 && vc < pc && pc < vk && vk < pk && pk < d.len()) {
        return None;
    }
    let mut rows = Vec::new();
    for (st, ctl, cend, code, kend) in [("vs", vc, pc, vk, pk), ("ps", pc, vk, pk, d.len())] {
        let c = d.get(ctl..)?;
        if ctl < 16 || nvn2(c) != ampere {
            return None;
        }
        let (suffix, nc, nk) = if ampere {
            (
                format!("#SEADPRIM@{ctl:#x}"),
                word(c, 0x30).max(0x48).min(c.len()),
                word(c, 0x44),
            )
        } else {
            if cend - ctl < 0x760 || !c.starts_with(CTL) {
                return None;
            }
            let (nc, nk) = (word(c, 0x20), word(c, 0x704));
            if !(0x760..=cend - ctl).contains(&nc) || !(0x80..=kend - code).contains(&nk) {
                return None;
            }
            ("#SEADPRIM#var0".to_owned(), nc, nk)
        };
        if stage(&c[..nc], d.get(code..code + nk)?, false)? != st {
            return None;
        }
        let s = Sections { ctl, nc, code, nk };
        s.check(d, st, "").ok()?;
        rows.push(s.row(suffix, st));
    }
    Some(rows)
}

fn table(d: &[u8]) -> bool {
    if d.len() < 32 {
        return false;
    }
    let (count, len) = (word(d, 0), word(d, 8));
    if word(d, 4) != 1 || !(1..=64).contains(&count) || len != 16 + 16 * count || len > d.len() {
        return false;
    }
    d[16..len].as_chunks::<16>().0.iter().all(|record| {
        let [c, nc, nk, z] = [0, 4, 8, 12].map(|p| word(record, p));
        z == 0
            && c & 3 == 0
            && c >= len
            && c + nc + nk <= d.len()
            && nvn2(&d[c..])
            && word(d, c + 0x30) == nc
            && word(d, c + 0x44) == nk
    })
}

#[derive(Default)]
struct Output {
    rows: Vec<Value>,
    pairs: Vec<[String; 2]>,
}

impl Output {
    fn pack(&mut self, data: &[u8], base: usize, end: usize) {
        let Some(d) = data.get(base..end.min(data.len())) else {
            return;
        };
        if d.len() < 0x20 || !d.starts_with(b"NDSR") {
            return;
        }
        // Prefer +0x10 on a tie. Data records can shift later pairs by
        // one 8-byte entry, even after a run of valid shader records.
        let score = |start| {
            d[start..]
                .as_chunks::<16>()
                .0
                .iter()
                .take(16)
                .filter(|s| d.get(word(*s, 0)..).is_some_and(nvn2))
                .count()
        };
        let mut at = if score(0x14) > score(0x10) {
            0x14
        } else {
            0x10
        };
        let mut vertex = None;
        while let Some(record) = d.get(at..at + 16) {
            if record == [0; 16] {
                break;
            }
            let c = word(record, 0);
            let Some(control) = d.get(c..).filter(|b| nvn2(b)) else {
                at += 8;
                continue;
            };
            at += 16;
            let code = word(record, 8);
            let nc = (word(record, 4) >> 4).max(0x48).min(control.len());
            let nk = word(control, 0x44);
            let Some(k) = d.get(code..code + nk) else {
                continue;
            };
            let Some(st) = stage(&control[..nc], k, false) else {
                continue;
            };
            let suffix = format!("#NDSR@{c:#x}");
            if st == "vs" {
                vertex = Some(c);
            }
            if st == "ps"
                && let Some(v) = vertex.take()
            {
                let pair = format!("#NDSR#{v:#x}");
                self.pairs.push([format!("#NDSR@{v:#x}"), pair.clone()]);
                self.pairs.push([suffix.clone(), pair]);
            }
            let s = Sections {
                ctl: base + c,
                nc,
                code: base + code,
                nk,
            };
            self.rows.push(s.row(suffix, st));
        }
    }

    fn loose(&mut self, d: &[u8], start: usize, tag: &str) {
        let Some(body) = d.get(start..) else { return };
        for rel in memmem::find_iter(body, CTL) {
            let ctl = start + rel;
            if ctl & 3 != 0 || !nvn2(&d[ctl..]) {
                continue;
            }
            let nc = word(d, ctl + 0x30);
            let code = ctl + nc;
            let nk = word(d, ctl + 0x44);
            if nc < 0x48 || code + nk > d.len() {
                continue;
            }
            if let Some(st) = stage(&d[ctl..code], &d[code..code + nk], false) {
                let s = Sections { ctl, nc, code, nk };
                self.rows.push(s.row(format!("#{tag}@{ctl:#x}"), st));
            }
        }
    }

    fn ndve(&mut self, d: &[u8]) {
        if d.len() < 24 {
            return;
        }
        let first = 24 + 8 * word(d, 20);
        let second = first + word(d, 8);
        let networks = second + word(d, 12);
        self.pack(d, first, second);
        self.pack(d, second, networks);
        self.loose(d, networks, "NDVE");
    }

    fn roul(&mut self, d: &[u8]) {
        if d.len() < 16 || !d.starts_with(b"ROUL") {
            return;
        }
        let end = 12 + word(d, 8);
        if end <= d.len() {
            self.pack(d, 12, end);
            self.loose(d, end, "ROUL");
        }
    }
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let mut out = Output::default();
    match fields["op"].as_str() {
        Some("table") => return Ok((json!(table(d)), Vec::new())),
        Some("nvn1") => out.rows = pair(d, false).unwrap_or_default(),
        Some("primitive") => {
            out.rows = pair(d, false).or_else(|| pair(d, true)).unwrap_or_default()
        }
        Some("pack") => out.pack(d, 0, d.len()),
        Some("ndve") => out.ndve(d),
        Some("roul") => out.roul(d),
        Some("loose") => out.loose(
            d,
            fields["start"].as_u64().context("Missing network start")? as usize,
            fields["tag"].as_str().context("Missing network tag")?,
        ),
        _ => bail!("Unknown network shader format"),
    }
    Ok((json!([out.rows, out.pairs]), Vec::new()))
}
