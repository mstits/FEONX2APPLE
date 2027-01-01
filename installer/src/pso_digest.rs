// SPDX-License-Identifier: MIT
//! Keep the byte-valued Python API. Rust asks the driver only for the
//! requested batch's entries when the caller already holds the digests.
use anyhow::{Context, Result, ensure};

const DIGEST: &str = r#"def _feo_digest(op, lib_dir, bases, computes, digests=None):
    def cached(action, names):
        if action != 'cached' or digests is None: raise ValueError('Unexpected Metal digest request')
        return [digests[name].hex() for name in names]
    request = dict(op=op, root=str(lib_dir), bases=list(bases), computes=list(computes))
    error, value = _feo_compiler(request, cached, ('pso-digest',))
    if error:
        if 'missing' in error: raise FileNotFoundError(error['missing'])
        if 'directory' in error: raise IsADirectoryError(error['directory'])
        if 'os' in error:
            code, path = error['os']
            raise OSError(code, os.strerror(code), path)
        raise ValueError(error['invalid'])
    return value


def _library_digests(lib_dir, bases, computes=()):
    rows = _feo_digest('table', lib_dir, bases, computes)
    return {name: bytes.fromhex(value) for name, value in rows}


def library_digest(lib_dir, bases, computes=(), digests=None):
    return _feo_digest('read' if digests is None else 'cached', lib_dir, bases, computes, digests)


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = "def _library_digests(";
    let stop = "def space_needed(";
    for anchor in [start, "def library_digest(", stop] {
        ensure!(
            script.matches(anchor).count() == 1,
            "Unexpected Metal digest anchor {anchor}"
        );
    }
    let begin = script.find(start).context("Missing Metal digest routine")?;
    let end = script.find(stop).context("Missing Metal digest boundary")?;
    ensure!(
        end > begin && script[begin..end].contains("def library_digest("),
        "Unexpected Metal digest layout"
    );
    script.replace_range(begin..end, DIGEST);
    Ok(())
}
