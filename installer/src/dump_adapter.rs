//! Use the same Rust inventory for the folder CLI and the Mac build driver.
//! Only the verified private copy of pack_dump.py is rewritten.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("scripts/pack_dump.py");
    let mut script = pinned(
        &path,
        "6dc0ead4d0553e06a1e49f8caff8630a3fc44c3acee0f5524bab72cd6997e5eb",
    )?;
    let start = script
        .find("def scan(dump):")
        .context("Missing folder scan")?;
    let end = script
        .find("def pick_icon(")
        .context("Missing folder controls")?;
    script.replace_range(
        start..end,
        r#"def _feo(mode, *args):
    cmd = [Path(__file__).resolve().parents[1] / 'dm/mac/feo-pack', mode, *args]
    try:
        result = subprocess.run(cmd, capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise Error(str(e)) from e
    if result.returncode: raise Error(result.stderr.strip().removeprefix('Error: ') or f'{mode} failed')
    return result.stdout.strip()


def inventory(dump):
    try: index = json.loads(_feo('dump-scan', dump))
    except ValueError as e: raise Error('Invalid folder inventory') from e
    base = Path(index['base']) if index['base'] is not None else None
    vers = {v: Path(p) for v, p in index['updates']}
    dlc = {tid: Path(p) for tid, p in index['dlc']}
    progs = {i: Path(p) for i, p, _ in index['programs']}
    ids = {i: pid for i, _, pid in index['programs']}
    return index['app'], vers, dlc, base, index['aoc_base'], progs, ids


def scan(dump):
    return inventory(dump)[:3]


"#,
    );
    let version = script
        .find("def pack_version(")
        .context("Missing version preparation")?;
    let start = version
        + script[version..]
            .find('\n')
            .context("Missing version body")?
        + 1;
    let end = start
        + script[start..]
            .find("    if under is not None: pack_layered(")
            .context("Missing image step")?;
    script.replace_range(
        start..end,
        r#"    other_roots = ([under] if under is not None else []) + list((siblings or {}).values())
    if _feo('dump-stage', src, out, str(app), *other_roots) not in ('kept', 'packed'):
        raise Error('Invalid folder staging result')
"#,
    );
    fs::write(path, script)?;
    Ok(())
}
