//! Feed each complete Metal archive to the Rust lookup index writer.
//! Existing callers can also query the indices without publishing a file.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("_ARCH_VD_EMPTY = ")
        .context("Missing PSO index layout")?;
    let end = start
        + driver[start..]
            .find("def write_changed(")
            .context("Missing PSO index boundary")?;
    driver.replace_range(start..end, r#"def _feo_archive_index(path, lib_dir, bases, computes=(), constants_map=None, tags=None, declared=None, sparse_off_false=None):
    libs = dict.fromkeys(lib for vl, _, fl, _ in bases for lib in (vl, fl))
    libs.update(dict.fromkeys(c[0] for c in computes))
    if tags is None:
        tags = {name: d[:16].hex() for name, d in _library_digests(lib_dir, bases, computes).items()}
    if declared is None: declared = {}
    missing = [name for name in libs if name not in declared]
    if missing: declared.update(_feo_declarations(lib_dir, missing))
    batch = dict(bases=bases, computes=computes, libraries={lib: (tags[lib], declared[lib]) for lib in libs},
                 constants=HOST_CONSTANTS if constants_map is None else constants_map,
                 sparse=list(sparse_off_false or ()), sparse_id=abi.SPARSE_OFF_FC, pool_id=abi.POOL_MARK_FC)
    return _feo_pso('pso-keys', dict(path=str(path) if path is not None else None, batch=batch))


def bundle_keys3(lib_dir, bases, computes=(), constants_map=None, tags=None, declared=None, sparse_off_false=None):
    return _feo_archive_index(None, lib_dir, bases, computes, constants_map, tags, declared, sparse_off_false)


def write_keys3(path, keys):
    _feo_pso('pso-keys', dict(path=str(path), keys=keys))


"#);
    // Combine generation and publication at both production call sites so
    // the per-pipeline u64 array never needs to cross the process boundary.
    for output in ["files[0]", "target"] {
        let prefix = format!("write_keys3({output}.with_suffix('.keys'), bundle_keys3(");
        ensure!(
            driver.matches(&prefix).count() == 1,
            "Unexpected {output} PSO publication"
        );
        let start = driver.find(&prefix).unwrap();
        let rest = &driver[start + prefix.len()..];
        let args = rest.lines().next().context("Missing PSO index arguments")?;
        let replacement = format!(
            "_feo_archive_index({output}.with_suffix('.keys'), {}",
            args.strip_suffix(')').context("Invalid PSO index call")?
        );
        driver.replace_range(start..start + prefix.len() + args.len(), &replacement);
    }
    Ok(())
}
