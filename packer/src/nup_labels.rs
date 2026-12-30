//! Resolve the package's display label and its control version together.
//! The driver uses them at different points in its version fallback order.
use super::{Source, control, hex, selection::Ids, wide, word};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    ffi::{OsStr, OsString},
    path::Path,
};

// NACP versions may have a build suffix. Only their leading one to three
// decimal components are part of the bundle version.
pub(crate) fn numeric_prefix(bytes: &[u8]) -> &str {
    let mut end = 0;
    for component in 0..3 {
        let mut next = end;
        if component > 0 {
            if bytes.get(next) != Some(&b'.') {
                break;
            }
            next += 1;
        }
        if !bytes.get(next).is_some_and(u8::is_ascii_digit) {
            break;
        }
        while bytes.get(next).is_some_and(u8::is_ascii_digit) {
            next += 1;
        }
        end = next;
    }
    std::str::from_utf8(&bytes[..end]).expect("Only ASCII digits and periods")
}

fn display(raw: &[u8], version: u32) -> &str {
    // A container version tag such as v131072 is not a display version.
    if raw == format!("v{version}").as_bytes() {
        return "";
    }
    let label = raw.strip_prefix(b"v").unwrap_or(raw);
    let digits = numeric_prefix(label);
    if label.len() <= 15 && digits.len() == label.len() {
        digits
    } else {
        ""
    }
}

pub(super) fn read(source: &Source, path: &Path, index: usize) -> Result<(Ids, Value)> {
    let table = source.table()?;
    let row = table
        .packages
        .get(index)
        .context("Invalid package number")?;
    let (nacp, raw) = control::version_data(&table, row, path, index)?;
    let label = display(&raw, word(row, 20));
    let (mut owner, mut aoc, mut version) = (0, 0, "");
    if let Some(data) = &nacp {
        ensure!(data.len() >= 0x3080, "Truncated NACP");
        version = numeric_prefix(&data[0x3060..0x3070]);
        aoc = wide(data, 0x3070);
        owner = wide(data, 0x3078);
    }
    let ids = ((owner != 0).then_some(owner), (aoc != 0).then_some(aoc));
    Ok((ids, json!({"display": label, "version": version})))
}

pub(super) fn run(path: &Path, args: &[OsString]) -> Result<()> {
    let [index, digest] = args else {
        anyhow::bail!("Expected a NUP package index and table digest")
    };
    let index = index
        .to_str()
        .context("Invalid package number")?
        .parse::<usize>()?;
    let source = Source::open(path)?;
    ensure!(
        digest == OsStr::new(&hex(&source.sha)),
        "Package index changed since selection"
    );
    let (_, versions) = read(&source, path, index)?;
    println!("{versions}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_prefix_and_package_label_have_different_boundaries() {
        for n in 0..=255u32 {
            let version = format!("{n}.{}.{}", 255 - n, n * n);
            let prefixed = format!("v{version}");
            assert_eq!(display(prefixed.as_bytes(), n), version);
            assert_eq!(display(version.as_bytes(), n), version);
            assert_eq!(display(format!("v{n}").as_bytes(), n), "");
            assert_eq!(display(format!("v{n}").as_bytes(), n + 1), n.to_string());
            let mut suffix = version.as_bytes().to_vec();
            suffix.push(n as u8);
            let expected = if (n as u8).is_ascii_digit() {
                std::str::from_utf8(&suffix).unwrap()
            } else {
                &version
            };
            assert_eq!(numeric_prefix(&suffix), expected);
            assert_eq!(
                display(&suffix, n),
                if expected.len() == suffix.len() {
                    expected
                } else {
                    ""
                }
            );
        }
        for (raw, prefix) in [
            (&b""[..], ""),
            (b"1.2.3.4", "1.2.3"),
            (b".1", ""),
            (b"1..2", "1"),
            (b"1.2.", "1.2"),
            (b" 3", ""),
            (b"1.2\0extra", "1.2"),
            (b"1.2 beta", "1.2"),
            (b"1234567890123456", "1234567890123456"),
            (b"vv1", ""),
            (b"\xd9\xa1", ""),
        ] {
            assert_eq!(numeric_prefix(raw), prefix);
            assert_eq!(display(raw, 42), "");
        }
        assert_eq!(display(b"v123456789012345", 42), "123456789012345");
        assert_eq!(display(b"v0042", 42), "0042");
    }
}
