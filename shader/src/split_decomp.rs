//! Native Yaz0, SARC, and EMZ handling shared by the shader splitter and
//! archive tools. Adapted from nxnative's shader_split.py and decomp.py (MIT).
use crate::split_aplib::{inflate_with, repeat, zlib_error};
use crate::split_binary::{span, word};
use anyhow::{Context, Result, bail, ensure};
use flate2::Decompress;
use serde_json::{Value, json};

const RATIO: usize = 91; // largest Yaz0 match: 0x111 bytes from three input bytes

fn yaz0(d: &[u8], label: &str, shared: bool, fast: bool) -> Result<Vec<u8>> {
    // Shared archive tools require a whole header. The splitter can probe
    // nested bytes directly, reporting a short stream against a partial size.
    ensure!(
        !shared || d.len() >= 16 && d.starts_with(b"Yaz0"),
        "{label}not a Yaz0 stream"
    );
    let size = d
        .get(4..)
        .unwrap_or_default()
        .iter()
        .take(4)
        .fold(0usize, |n, &b| n << 8 | usize::from(b));
    let limit = d.len().saturating_sub(16).saturating_mul(RATIO);
    ensure!(
        !shared || size <= limit,
        "{label}Yaz0 stream of {} bytes would expand to {size} (exceeds {RATIO} to 1)",
        d.len()
    );

    // Grow large buffers only as data arrives. The estimate also keeps
    // one bad length field from reserving gigabytes up front.
    let mut out = Vec::with_capacity(size.min(limit).min(4 << 20));
    let mut at = 16;
    let truncated = |item: &str, decoded: usize| {
        if shared {
            anyhow::anyhow!("{label}truncated Yaz0 {item} at {decoded:#x}/{size:#x}")
        } else {
            anyhow::anyhow!(
                "{label}: the Yaz0 stream ends at {:#x} with {decoded:#x} of its {size:#x} bytes decoded",
                d.len()
            )
        }
    };
    while out.len() < size {
        let mut tag = *d.get(at).ok_or_else(|| truncated("stream", out.len()))?;
        at += 1;
        if fast && tag == 0xff && size - out.len() >= 8 && at + 8 <= d.len() {
            out.extend_from_slice(&d[at..at + 8]);
            at += 8;
            continue;
        }
        for _ in 0..8 {
            if out.len() >= size {
                break;
            }
            if tag & 0x80 != 0 {
                out.push(*d.get(at).ok_or_else(|| truncated("literal", out.len()))?);
                at += 1;
            } else {
                let pair = d
                    .get(at..at + 2)
                    .ok_or_else(|| truncated("back-reference", out.len()))?;
                at += 2;
                let distance = ((usize::from(pair[0]) & 15) << 8 | usize::from(pair[1])) + 1;
                let count = if pair[0] < 16 {
                    let tail = d
                        .get(at)
                        .ok_or_else(|| truncated("extended length", out.len()))?;
                    at += 1;
                    0x12 + usize::from(*tail)
                } else {
                    2 + usize::from(pair[0] >> 4)
                };
                if distance > out.len() {
                    if shared {
                        bail!(
                            "{label}Yaz0 back-reference distance {distance} past output {}",
                            out.len()
                        )
                    }
                    bail!(
                        "{label}: a back-reference at {at:#x} reaches {:#x} bytes before the start",
                        distance - out.len()
                    )
                }
                // The archive diagnostic path reports an overlong final
                // match. The fast and splitter paths crop it at the boundary.
                ensure!(
                    !shared || fast || count <= size - out.len(),
                    "{label}Yaz0 decoded {:#x} bytes, expected {size:#x}",
                    out.len() + count
                );
                let copy = count.min(size - out.len());
                repeat(&mut out, distance, copy);
            }
            tag <<= 1;
        }
    }
    Ok(out)
}

fn sarc(d: &[u8], label: &str, dictionaries: bool) -> Result<Value> {
    ensure!(
        !dictionaries || d.len() >= 20 && d.starts_with(b"SARC"),
        "{label}: not a SARC archive"
    );
    let bom = d.get(6..).unwrap_or_default();
    let little = match &bom[..bom.len().min(2)] {
        [0xff, 0xfe] => true,
        [0xfe, 0xff] => false,
        bad => {
            let hex = bad.iter().map(|b| format!("{b:02x}")).collect::<String>();
            bail!("{label}: invalid SARC byte-order mark {hex}")
        }
    };
    let u16_at = |at: usize| {
        let raw = [d[at], d[at + 1]];
        usize::from(if little {
            u16::from_le_bytes(raw)
        } else {
            u16::from_be_bytes(raw)
        })
    };
    let u32_at = |at: usize| {
        let raw = d[at..at + 4].try_into().unwrap();
        (if little {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        }) as usize
    };
    span(d, 4, 12, &format!("{label} SARC header"))?;
    let (sfat, data) = (u16_at(4), u32_at(12));
    ensure!(
        !dictionaries || sfat >= 20 && sfat + 12 <= d.len() && &d[sfat..sfat + 4] == b"SFAT",
        "{label}: invalid SARC SFAT header"
    );
    span(d, (sfat + 6) as u128, 2, &format!("{label} SFAT header"))?;
    let count = u16_at(sfat + 6);
    let names = sfat + 12 + 16 * count + 8;
    ensure!(
        (names..=d.len()).contains(&data),
        "{label}: SARC data at {data:#x}, its {count} entries and the names end at {names:#x}, the archive at {:#x}",
        d.len()
    );
    let available = d.len() - data;
    let mut rows = Vec::new();
    for i in 0..count {
        let at = sfat + 12 + i * 16;
        let (attr, start, end) = (u32_at(at + 4), u32_at(at + 8), u32_at(at + 12));
        if !dictionaries && start == end && start <= available + 0x100 {
            continue;
        }
        if start > end || end > available {
            // Preserve the splitter generator's order. A previous member
            // can fail on its own before the caller requests this one.
            let error = format!(
                "{label}: SARC member {i} at {start:#x}..{end:#x} of the data lies outside its {available:#x} bytes"
            );
            if dictionaries {
                bail!(error)
            }
            return Ok(json!([rows, error]));
        }
        let (a, b) = (data + start, data + end);
        if dictionaries {
            if b - a >= 8 && d[a..a + 4] == [0x37, 0xa4, 0x30, 0xec] {
                rows.push(json!([word(d, a + 4), a, b]));
            }
        } else {
            // Keep names as ranges too. Multiple entries may share one
            // long string, so copying it per row can dwarf the archive.
            let name = if attr >> 24 == 0 {
                None
            } else {
                let offset = (names + (attr & 0xffffff) * 4).min(d.len());
                let len = memchr::memchr(0, &d[offset..]).unwrap_or(d.len() - offset);
                Some([offset, offset + len])
            };
            rows.push(json!([i, name, a, b]));
        }
    }
    Ok(if dictionaries {
        Value::Array(rows)
    } else {
        json!([rows, null])
    })
}

fn emz(d: &[u8], label: &str, limit: usize) -> Result<Vec<u8>> {
    span(d, 8, 8, &format!("{label} EMZ header"))?;
    let (size, start) = (word(d, 8), word(d, 12));
    ensure!(
        (16..d.len()).contains(&start),
        "{label}: invalid EMZ stream offset {start:#x}"
    );
    ensure!(
        size <= limit,
        "{label}: EMZ expands beyond the archive byte budget"
    );
    let mut decoded = Vec::new();
    let consumed = inflate_with(Decompress::new(false), &d[start..], &mut decoded, size + 1)
        .map_err(|e| anyhow::anyhow!("{label}: invalid EMZ Deflate stream ({})", zlib_error(&e)))?;
    ensure!(
        decoded.len() == size && consumed == Some(d.len() - start),
        "{label}: EMZ stream does not end at its declared size ({size} bytes)"
    );
    Ok(decoded)
}

pub(crate) fn run(d: &[u8], fields: &Value) -> Result<(Value, Vec<u8>)> {
    let label = fields["label"].as_str().context("Missing archive label")?;
    match fields["op"].as_str() {
        Some("yaz0") => Ok((
            Value::Null,
            yaz0(d, label, fields["shared"] == true, fields["fast"] == true)?,
        )),
        Some("sarc") => Ok((sarc(d, label, fields["dictionaries"] == true)?, Vec::new())),
        Some("emz") => Ok((
            Value::Null,
            emz(
                d,
                label,
                fields["limit"].as_u64().context("Missing EMZ limit")? as usize,
            )?,
        )),
        _ => bail!("Unknown archive decompression operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_yaz0_copies_and_diagnostic_length_checks() -> Result<()> {
        let mut data = b"Yaz0\0\0\0\0padding.\xe0abc\0\x02\xff".to_vec();
        for n in 3u32..=276 {
            data[4..8].copy_from_slice(&n.to_be_bytes());
            let expected = &b"abc".repeat(92)[..n as usize];
            for fast in [false, true] {
                assert_eq!(yaz0(&data, "test", false, fast)?, expected);
            }
            assert_eq!(yaz0(&data, "", true, true)?, expected);
            assert_eq!(yaz0(&data, "", true, false).is_ok(), matches!(n, 3 | 276));
        }
        Ok(())
    }

    #[test]
    fn bad_sizes_do_not_allocate_against_header() {
        let data = b"Yaz0\xff\xff\xff\xffpadding.\x80x";
        assert!(
            yaz0(data, "test", false, true)
                .unwrap_err()
                .to_string()
                .contains("0x1 of its")
        );
        assert!(
            yaz0(data, "", true, true)
                .unwrap_err()
                .to_string()
                .contains("exceeds 91")
        );
        for i in 0..data.len() {
            assert!(sarc(&data[..i], "test", false).is_err());
            assert!(emz(&data[..i], "test", usize::MAX).is_err());
        }
    }
}
