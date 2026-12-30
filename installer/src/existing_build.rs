//! Keep the driver's Path objects and family API. Normal builds discover all
//! candidate types in one pass, then validate any existing images afresh.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def dump_folder(folder):")
        .context("Missing folder discovery")?;
    let end = start
        + driver[start..]
            .find("def profile_key(")
            .context("Missing discovery boundary")?;
    driver.replace_range(start..end, r#"def _feo_inputs(path, mode='probe'):
    nups, kind, existing = json.loads(_feo_pack('existing-build', mode, path))
    return [Path(p) for p in nups], kind, existing


def dump_folder(folder):
    return _feo_inputs(folder, 'folder')[1] == 'folder'


def existing_build_folder(folder):
    return _feo_inputs(folder, 'looks')[2]


def scan_existing_build(folder, want=None):
    args = () if want is None else (f'{want:016X}',)
    app, versions = json.loads(_feo_pack('existing-build', 'scan', folder, *args))
    return app, dict(base=None, updates=[(int(v), Path(p)) for v, p in versions], dlc=[], extracted=True)


def nup_files(path):
    return _feo_inputs(path, 'nups')[0]


"#);
    for (line, replacement) in [
        (
            "    nup = nup_files(nsp_dir)",
            "    nup, dump, existing = _feo_inputs(nsp_dir)\n",
        ),
        (
            "    dump = 'nup' if nup else 'folder' if dump_folder(nsp_dir) else None",
            "",
        ),
        (
            "    existing = False if dump else existing_build_folder(nsp_dir)",
            "",
        ),
    ] {
        ensure!(
            driver.matches(line).count() == 1,
            "Unexpected Mac build input selector {line}"
        );
        let start = driver.find(line).unwrap();
        let end = start
            + driver[start..]
                .find('\n')
                .context("Missing selector line end")?;
        driver.replace_range(start..=end, replacement);
    }
    Ok(())
}
