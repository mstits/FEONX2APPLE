//! Reuse base classification and version fields returned by the Rust selector. Packages skipped by
//! its lazy owner and add-on searches are looked up only when requested.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let anchor =
        "    result = _feo_run('nup-scan', '-' if program is None else str(program), args)\n";
    let at = script.find(anchor).context("Missing NUP scan adapter")? + anchor.len();
    script.insert_str(
        at,
        r#"    for i, versions in result['labels']: n.packages[i]._feo_versions = versions
    if 'app_base' in result:
        i, empty = result['app_base']
        n.packages[i]._feo_base_empty = empty
"#,
    );
    let from = script
        .find("def display_label(k):")
        .context("Missing NUP display label")?;
    let to = from
        + script[from..]
            .find("def app_package(n):")
            .context("Missing NUP application metadata")?;
    script.replace_range(
        from..to,
        r#"def _versions(k):
    if not hasattr(k, '_feo_versions'):
        k._feo_versions = _feo_run('nup-label', k.nup.path, [str(k.index), k.nup.toc_sha.hex()])
    return k._feo_versions


def display_label(k):
    return _versions(k)['display']


def package_version(k):
    return _versions(k)['version']


"#,
    );
    // Package.meta is still used by upstream metadata inspection tests.
    // The driver no longer needs the display label's regular expression.
    let imports = "import argparse, hashlib, io, mmap, os, re, shutil, struct, sys";
    let start = script.find(imports).context("Missing NUP imports")?;
    script.replace_range(
        start..start + imports.len(),
        "import argparse, hashlib, io, mmap, os, shutil, struct, sys",
    );
    Ok(())
}
