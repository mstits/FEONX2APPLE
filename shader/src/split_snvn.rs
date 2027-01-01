//! Retro Studios RFRM chunk traversal and SNVN/NVN2 program records.
//! A stream magic alone isn't enough to identify a record. Validate both
//! sizes and the complete compressed span before parsing its stages.
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress, Status};
use regex::bytes::Regex;
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use serde_json::{Value, json};
use std::{io::Read, sync::LazyLock};

const CTL: &[u8] = &[0x34, 0x12, 0x76, 0x98];
const NVN2_CTL: usize = 0x48;
static STREAM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:x|\x28\xb5\x2f\xfd)").unwrap());

fn field<const N: usize>(data: &[u8], at: usize) -> Result<[u8; N]> {
    let end = at + N;
    let bytes = data.get(at..end).with_context(|| format!(
        "unpack_from requires a buffer of at least {end} bytes for unpacking {N} bytes at offset {at} (actual buffer size is {})", data.len()
    ))?;
    Ok(bytes.try_into().unwrap())
}

/// Forms set the order for all descendants. Top-level chunks without an
/// explicit order use the smaller interpretation of the stored length.
fn chunks(data: &[u8], start: usize, end: usize, order: Option<&str>) -> Result<Value> {
    let mut rows = Vec::new();
    let mut stack = vec![(start, end, order)];
    while let Some((mut cur, stop, forced)) = stack.pop() {
        while stop.saturating_sub(cur) >= 24 {
            let bytes = field(data, cur + 4)?;
            let (le, be) = (u64::from_le_bytes(bytes), u64::from_be_bytes(bytes));
            let order = forced.unwrap_or(if le < be { "<" } else { ">" });
            let size = if matches!(order, ">" | "!") { be } else { le } as usize;
            let payload = cur + 24;
            let end = payload.saturating_add(size);
            if &data[cur..cur + 4] == b"RFRM" {
                // Some archives include the eight-byte form descriptor in
                // the declared length. Honor the enclosing boundary.
                let form_end = end
                    .checked_add(8)
                    .filter(|&n| n <= stop)
                    .unwrap_or(end.min(stop));
                if payload + 8 <= form_end {
                    stack.push((form_end, stop, forced));
                    stack.push((payload + 8, form_end, Some(order)));
                    break;
                }
                cur = form_end;
            } else {
                if end > stop {
                    break;
                }
                rows.push(json!([payload, end, order]));
                cur = end;
            }
        }
    }
    Ok(Value::Array(rows))
}

/// A program can contain multiple Zstandard frames, including an empty
/// trailing one. Stop after one extra byte if a candidate lies about its size.
fn zstd(mut src: &[u8], size: usize, raw: &mut Vec<u8>, decoder: &mut FrameDecoder) -> Option<()> {
    while !src.is_empty() {
        let magic = u32::from_le_bytes(src.get(..4)?.try_into().ok()?);
        if (0x184d2a50..=0x184d2a5f).contains(&magic) {
            let skip = u32::from_le_bytes(src.get(4..8)?.try_into().ok()?);
            src = src.get(8 + skip as usize..)?;
            continue;
        }
        let descriptor = *src.get(4)?;
        let base = raw.len();
        let stream = StreamingDecoder::new_with_decoder(&mut src, &mut *decoder).ok()?;
        stream
            .take((size - base + 1) as u64)
            .read_to_end(raw)
            .ok()?;
        if raw.len() > size
            || !decoder.is_finished()
            || descriptor & 0xe0 != 0 && decoder.content_size() != (raw.len() - base) as u64
            || decoder
                .get_checksum_from_data()
                .is_some_and(|sum| decoder.get_calculated_checksum() != Some(sum))
        {
            return None;
        }
    }
    Some(())
}

fn inflate(src: &[u8], size: usize, raw: &mut Vec<u8>, decoder: &mut FrameDecoder) -> bool {
    raw.clear();
    if src[0] == 0x78 {
        // Let flate2 initialize the reserved space. A spurious stream
        // header can otherwise zero up to 17 MiB before failing.
        raw.reserve(size + 1);
        let mut z = Decompress::new(true);
        let status = z.decompress_vec(src, raw, FlushDecompress::Finish);
        matches!(status, Ok(Status::StreamEnd))
            && z.total_in() == src.len() as u64
            && raw.len() == size
    } else {
        zstd(src, size, raw, decoder).is_some() && raw.len() == size
    }
}

fn stages(
    raw: &[u8],
    code_len: usize,
    nvn2: bool,
    label: &str,
    base: usize,
) -> Result<Vec<[usize; 4]>> {
    let mut stages = Vec::new();
    let (mut ctl, mut code) = (code_len, 0);
    while ctl < raw.len() {
        ensure!(
            raw[ctl..].starts_with(CTL),
            "{label}: no control section at {ctl:#x}"
        );
        let word = |offset| field(raw, ctl + offset).map(|b| u32::from_le_bytes(b) as usize);
        let (ctrl_size, code_size) = if nvn2 {
            ensure!(
                raw.len() - ctl >= NVN2_CTL && raw[ctl + 4..ctl + 8] == [0xc9, 0, 0, 0],
                "{label}: bad NVN2 control section at {ctl:#x}"
            );
            let (n, k) = (word(0x30)?, word(0x44)?);
            ensure!(
                n >= NVN2_CTL && ctl + n <= raw.len() && code + k <= code_len,
                "{label}: bad NVN2 stage lengths at {ctl:#x}"
            );
            (n, k)
        } else {
            let (n, k) = (word(0x20)?, word(0x704)?);
            // Optional entries follow a Maxwell section but aren't counted
            // in the section's own length.
            let extra = field::<8>(raw, ctl + 0x7e8)?;
            let offset = u32::from_le_bytes(extra[..4].try_into().unwrap()) as usize;
            let size = u32::from_le_bytes(extra[4..].try_into().unwrap()) as usize;
            let n = if size != 0 && offset >= n {
                offset + size
            } else {
                n
            };
            ensure!(n != 0, "{label}: empty control section at {ctl:#x}");
            (n, k)
        };
        stages.push([
            base + ctl,
            base + (ctl + ctrl_size).min(raw.len()),
            base + code,
            base + code + code_size,
        ]);
        ctl += ctrl_size;
        code += code_size;
        if ctl < raw.len() && !raw[ctl..].starts_with(CTL) {
            ctl = code_len + (ctl - code_len).next_multiple_of(16);
        }
    }
    ensure!(
        code == code_len,
        "{label}: the code areas end at {code:#x}, the control sections start at {code_len:#x}"
    );
    Ok(stages)
}

fn records(
    data: &[u8],
    start: usize,
    end: usize,
    big: bool,
    fields: &Value,
) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing record label")?;
    let nvn2 = fields["nvn2"].as_bool().unwrap_or(false);
    let kind = if nvn2 { "NVN2" } else { "SNVN" };
    let mut decoder = FrameDecoder::new();
    let mut raw = Vec::new();
    let mut out = Vec::new();
    let mut rows = Vec::new();
    let mut pos = start.saturating_add(13);
    let region = &data[..end.min(data.len())];
    while pos < region.len() {
        let Some(found) = STREAM.find_at(region, pos) else {
            break;
        };
        let at = found.start();
        pos = at + 1;
        let word = |back: usize| {
            let bytes = data[at - back..at - back + 4].try_into().unwrap();
            if big {
                u32::from_be_bytes(bytes) as usize
            } else {
                u32::from_le_bytes(bytes) as usize
            }
        };
        let (code, ctl, stored) = (word(13), word(9), word(4));
        if ctl == 0
            || !ctl.is_multiple_of(4)
            || ctl >= 1 << 20
            || code >= 1 << 24
            || stored == 0
            || stored > end - at
        {
            continue;
        }
        let src = &data[at..(at + stored).min(data.len())];
        if !inflate(src, code + ctl, &mut raw, &mut decoder) {
            continue;
        }
        let name = format!("{label} {kind} record @{at:#x}");
        let program = stages(&raw, code, nvn2, &name, out.len())?;
        rows.push(json!([at, program]));
        out.extend_from_slice(&raw);
        pos = at + stored;
    }
    Ok((Value::Array(rows), out))
}

pub(crate) fn run(data: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let start = fields["start"].as_u64().context("Missing range start")? as usize;
    let end = fields["end"].as_u64().context("Missing range end")? as usize;
    let order = fields["order"].as_str();
    match fields["op"].as_str() {
        Some("chunks") => Ok((chunks(data, start, end, order)?, Vec::new())),
        Some("records") => records(data, start, end, matches!(order, Some(">" | "!")), fields),
        _ => bail!("Unknown SNVN operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_order_applies_only_inside_the_form() {
        let mut data = b"RFRM".to_vec();
        data.extend_from_slice(&24_u64.to_le_bytes());
        data.extend_from_slice(&[0; 20]);
        data.extend_from_slice(b"SNVN");
        data.extend_from_slice(&[0; 20]);
        data.extend_from_slice(b"NVN2");
        data.extend_from_slice(&1_u64.to_be_bytes());
        data.extend_from_slice(&[0; 13]);
        assert_eq!(
            chunks(&data, 0, data.len(), None).unwrap(),
            json!([[56, 56, "<"], [80, 81, ">"]])
        );
    }

    #[test]
    fn zero_length_control_cannot_stall_the_reader() {
        let mut data = [0; 0x880];
        data[..4].copy_from_slice(CTL);
        let err = stages(&data, 0, false, "fixture", 0).unwrap_err();
        assert_eq!(err.to_string(), "fixture: empty control section at 0x0");
    }
}
