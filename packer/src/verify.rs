//! Check the entire file table in order, including artifacts and records
//! not reached by a package tree. The driver sums the final counts across
//! split containers and fails the build if any member is damaged.
use super::{Source, hex, index};
use crate::codec::Worker;
use anyhow::{Result, ensure};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
};

// Diagnostics share a line-oriented pipe with the completion count. Keep
// control characters in names from injecting extra lines into that stream.
fn label(bytes: &[u8]) -> String {
    let bounded = &bytes[..bytes.len().min(1024)];
    let mut text = String::from_utf8_lossy(bounded).replace(char::is_control, "�");
    if bytes.len() > bounded.len() {
        text.push('…');
    }
    text
}

fn grouped(n: usize) -> String {
    let mut text = n.to_string();
    for i in (1..text.len()).rev().skip(2).step_by(3) {
        text.insert(i, ',');
    }
    text
}

pub(super) fn run(path: &Path, args: &[OsString]) -> Result<()> {
    let [expected] = args else {
        anyhow::bail!("Expected the NUP table digest")
    };
    let source = Source::open(path)?;
    ensure!(
        expected == OsStr::new(&hex(&source.sha)),
        "Package index changed since selection"
    );
    let table = source.table()?;
    let mut worker = Worker::new();
    let mut out = io::stdout().lock();
    let path = label(path.as_os_str().as_encoded_bytes());
    let mut bad = 0usize;
    for (i, row) in table.files.iter().enumerate() {
        if let Err(error) = worker.copy(&table.extent(row), &mut io::sink()) {
            let name = label(index::name(row, table.pool)?);
            writeln!(out, "[RED] {path}: {name}: {error}")?;
            bad += 1;
        }
        if (i + 1).is_multiple_of(50_000) {
            writeln!(
                out,
                "  {} of {} files checked, {bad} damaged",
                grouped(i + 1),
                grouped(table.files.len())
            )?;
        }
    }
    writeln!(out, "{bad}")?;
    Ok(())
}
