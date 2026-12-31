//! Keep Python's driver API at the boundary. Probe a folder in bounded
//! batches so startup cost is independent of the usual package count.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "def pfs0_names(path):",
            "KEYS_RED =",
            r#"def _feo_inventory(mode, *args):
    return json.loads(_feo_pack('container-inventory', mode, *args))


def pfs0_names(path):
    return _feo_inventory('pfs0', path)


def hfs0_names(f, off):
    try:
        p = subprocess.run([_FEO_PACK, 'container-inventory', 'hfs0', str(off)],
                           stdin=f, capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if p.returncode: raise BuildError(p.stderr.strip().removeprefix('Error: ') or 'Cannot read HFS0 directory')
    cursor, rows = json.loads(p.stdout)
    f.seek(cursor)
    return [tuple(row) for row in rows]


def package_names(path):
    return _feo_inventory('names', path)


def is_package(path):
    return _feo_inventory('probe', path)[0][1]


def _feo_package_headers(paths):
    for i in range(0, len(paths), 128):
        batch = paths[i:i+128]
        yield from zip(batch, _feo_inventory('probe', *batch), strict=True)


"#,
        ),
        (
            "    for p in listing:\n        if p.stat().st_size == 0:",
            "        beside = next(",
            r#"    for p, (size, recognized) in _feo_package_headers(listing):
        if not size:
            say(f'skipping an empty file: {p.name}'); continue
        if not recognized:
            say(f'skipping {p.name}: neither an NSP (PFS0) nor an XCI (HEAD at 0x100)'); continue
"#,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected container inventory hook {start}"
        );
        let from = driver
            .find(start)
            .context("Missing container inventory hook")?;
        let to = from
            + driver[from..]
                .find(end)
                .context("Missing container inventory boundary")?;
        driver.replace_range(from..to, replacement);
    }
    Ok(())
}
