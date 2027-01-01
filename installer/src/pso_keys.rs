//! Feed each complete Metal archive to the Rust lookup index writer.
//! Existing callers can also query the indices without publishing a file.
use anyhow::{Context, Result};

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
    Ok(())
}
