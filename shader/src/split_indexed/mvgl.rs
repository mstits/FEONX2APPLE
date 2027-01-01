//! MDB1 (Media.Vision) legacy and wide tables, and version 0 Doboz streams.
use super::{lz4, number};
use crate::split_aplib::repeat;
use crate::split_binary::{pointer, word};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

fn half(d: &[u8], at: usize) -> usize {
    u16::from_le_bytes(d[at..at + 2].try_into().unwrap()) as usize
}

struct Tables {
    wide: bool,
    trees: usize,
    names: usize,
    records: usize,
    start: usize,
    size: usize,
}

impl Tables {
    fn layout(&self) -> (usize, usize, usize, usize) {
        if self.wide {
            (32, 16, 128, 16)
        } else {
            (20, 8, 64, 12)
        }
    }

    fn matches(&self, file: usize) -> bool {
        let (header, tree, name, record) = self.layout();
        header + self.trees * tree + self.names * name + self.records * record == self.start
            && self.start <= self.size
            && self.size <= file
    }

    fn parse(d: &[u8], path: &str) -> Result<Self> {
        ensure!(
            d.len() >= 20 && d.starts_with(b"MDB1"),
            "{path}: not an MVGL archive"
        );
        if d.len() >= 32 {
            let wide = Self {
                wide: true,
                trees: word(d, 4),
                names: word(d, 8),
                records: word(d, 12),
                start: pointer(d, 16) as usize,
                size: pointer(d, 24) as usize,
            };
            if wide.matches(d.len()) {
                return Ok(wide);
            }
        }
        let legacy = Self {
            wide: false,
            trees: half(d, 4),
            names: half(d, 6),
            records: word(d, 8),
            start: word(d, 12),
            size: word(d, 16),
        };
        ensure!(
            legacy.matches(d.len()),
            "{path}: unrecognized MVGL header layout"
        );
        Ok(legacy)
    }

    // Retain source order. Python's mapping keeps the last duplicate, preserving
    // insertion order for callers walking a whole archive (including GL).
    fn index(&self, d: &[u8], path: &str, shaders: bool) -> Result<Value> {
        let (header, tree, name, record) = self.layout();
        let names = header + self.trees * tree;
        let records = names + self.names * name;
        let mut files = Vec::new();
        for (k, node) in d[header..names].chunks_exact(tree).enumerate() {
            let (idx, missing) = if self.wide {
                (word(node, 4), 0xffff_ffff)
            } else {
                (half(node, 2), 0xffff)
            };
            if idx == missing {
                continue;
            }
            ensure!(
                k < self.names && idx < self.records,
                "{path}: MVGL table index out of range"
            );
            let at = records + idx * record;
            let off = if self.wide {
                pointer(d, at) as usize
            } else {
                word(d, at)
            };
            let raw = word(d, at + record - 8);
            let stored = word(d, at + record - 4);
            ensure!(
                stored <= raw && off as u128 + stored as u128 <= (self.size - self.start) as u128,
                "{path}: MVGL entry {idx} lies outside archive data"
            );
            let at = names + k * name;
            let text = &d[at..at + name];
            if shaders && !text[..4].eq_ignore_ascii_case(b"shad") {
                continue;
            }
            let mut full: String = text[4..]
                .iter()
                .take_while(|&&b| b != 0)
                .copied()
                .map(char::from)
                .collect();
            full.push('.');
            full.extend(text[..4].iter().copied().map(char::from));
            full.truncate(full.trim_end_matches(['\0', ' ']).len());
            files.push(json!([full, self.start + off, raw, stored]));
        }
        Ok(Value::Array(vec![
            self.wide.into(),
            self.start.into(),
            self.size.into(),
            Value::Array(files),
        ]))
    }
}

fn little(d: &[u8]) -> usize {
    let mut bytes = [0; 8];
    bytes[..d.len()].copy_from_slice(d);
    u64::from_le_bytes(bytes) as usize
}

// The reference decoder permits eight zero bytes of lookahead at the
// end. Synthesize them on demand instead of copying every input buffer.
fn padded_word(d: &[u8], pos: usize) -> usize {
    if pos + 4 <= d.len() {
        word(d, pos)
    } else {
        little(d.get(pos..).unwrap_or_default())
    }
}

fn doboz(d: &[u8]) -> Result<Vec<u8>> {
    let &attr = d.first().context("empty doboz stream")?;
    ensure!(attr & 7 == 0, "doboz version {}", attr & 7);
    let width = usize::from(attr >> 3 & 7) + 1;
    let start = 1 + 2 * width;
    ensure!(d.len() >= start, "truncated doboz header");
    let raw = little(&d[1..1 + width]);
    let stored = little(&d[1 + width..start]);
    if attr & 128 != 0 {
        return Ok(d[start..]
            .get(..raw)
            .context("truncated stored doboz payload")?
            .to_vec());
    }
    let mut out = Vec::new();
    let mut pos = start;
    let mut ctl = 1;
    let mut tail = false;
    while out.len() < raw {
        if ctl == 1 {
            ctl = padded_word(d, pos);
            pos += 4;
        }
        if tail || ctl & 1 == 0 {
            // Once the first tail literal is reached, ignore the remaining
            // control bits, still consuming any control words they delimit.
            tail |= raw - out.len() <= 8;
            ensure!(pos < d.len() + 8, "index out of range");
            out.push(d.get(pos).copied().unwrap_or(0));
            pos += 1;
        } else {
            let bits = padded_word(d, pos);
            let (distance, len, bytes) = match bits & 7 {
                0 | 4 => ((bits & 0xff) >> 2, 3, 1),
                1 | 5 => ((bits & 0xffff) >> 2, 3, 2),
                2 | 6 => ((bits & 0xffff) >> 6, 3 + (bits >> 2 & 15), 2),
                3 => ((bits & 0xff_ffff) >> 8, 3 + (bits >> 3 & 31), 3),
                _ => (bits >> 11, 3 + (bits >> 3 & 255), 4),
            };
            pos += bytes;
            ensure!(
                distance != 0 && distance <= out.len(),
                "doboz match out of range"
            );
            repeat(&mut out, distance, len);
        }
        ctl >>= 1;
    }
    ensure!(
        pos - start <= stored.saturating_add(4),
        "doboz stream overrun"
    );
    Ok(out)
}

pub(super) fn run(op: &str, d: &[u8], fields: &Value, path: &str) -> Result<(Value, Vec<u8>)> {
    let data = match op {
        "index" => {
            return Ok((
                Tables::parse(d, path)?.index(d, path, fields["shaders"] == true)?,
                Vec::new(),
            ));
        }
        "doboz" => doboz(d)?,
        "lz4" => {
            let size = number(fields, "size")?;
            let out = lz4(d, size, "")?;
            ensure!(
                out.len() == size,
                "LZ4 decoded {:#x} bytes, expected {size:#x}",
                out.len()
            );
            out
        }
        _ => bail!("Unknown MDB1 reader"),
    };
    Ok((Value::Null, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_and_match_bounds() {
        assert!(doboz(&[0x38; 16]).is_err());
        assert!(doboz(&[0, 10, 5, 1, 0, 0, 128, 4]).is_err());
        assert!(
            doboz(&[
                0xb8, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0
            ])
            .is_err()
        );
        assert_eq!(doboz(&[0x80, 2, 0, 18, 19]).unwrap(), [18, 19]);
    }
}
