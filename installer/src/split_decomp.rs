//! Decompression is also used before shader splitting. Keep the shared
//! loader in dm/tools, so the archive utilities need no game profile.
use crate::shader_split::section;
use anyhow::{Context, Result};
use std::fmt::Write;

pub(crate) fn helper(script: &mut String, revision: &str) -> Result<()> {
    section(script, "import ctypes\n", "import importlib", "")?;
    section(script, "_YAZ0_FN = False", "def zstd_mod(", "\n")?;
    section(
        script,
        "def sarc_zs_dicts(",
        "def lz4_block(",
        r#"def sarc_zs_dicts(data, label='/Pack/ZsDic.pack.zs'):
    entries, _ = _scan_data('decomp', data, op='sarc', label=str(label), dictionaries=True)
    return {did: data[a:b] for did, a, b in entries}


"#,
    )?;
    let start = script
        .find("def _yaz0_native():")
        .context("Missing shared Yaz0 decoder")?;
    script.truncate(start);
    // Include the Rust source revision in keys that already hash decomp.py,
    // including split jobs and archive utilities outside the shader pipeline.
    writeln!(script, "_FEO_SHADER_REVISION = '{revision}'")?;
    script.push_str(crate::split_scan::BRIDGE);
    script.push_str(
        r#"
def yaz0_decompress(data, *, where=None):
    prefix = f'{where}: ' if where else ''
    return _scan_data('decomp', data, op='yaz0', label=prefix, shared=True,
                      fast=os.environ.get('DM_YAZ0_NATIVE') != '0')[1]
"#,
    );
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "cf, ctypes, functools, glob,",
        " hashlib,",
        "cf, glob,",
    )?;
    section(
        script,
        "YAZ0_RUNS = ",
        "NV_STAGES = ",
        r#"_YAZ0_NATIVE = os.environ.get('DM_YAZ0_NATIVE') != '0'

def yaz0(s, label='Yaz0'):
    try: return _scan_data('decomp', s, op='yaz0', label=str(label), fast=_YAZ0_NATIVE)[1]
    except ValueError as e: red(str(e))

def sarc_members(d, label='SARC'):
    try: (rows, error), _ = _scan_data('decomp', d, op='sarc', label=str(label))
    except ValueError as e: red(str(e))
    for i, name, a, b in rows:
        yield (f'#{i}' if name is None else d[name[0]:name[1]].decode('utf-8','replace')), d[a:b]
    if error: red(error)

"#,
    )?;
    // Workers no longer build or load a separate C implementation.
    for _ in 0..2 {
        let start = script
            .find("    yaz0_ok = _YAZ0_NATIVE and yaz0_native() is not None")
            .context("Missing Yaz0 worker flag")?;
        let len = script[start..].find('\n').context("Missing worker pool")?;
        script.replace_range(start..start + len, "    yaz0_ok = _YAZ0_NATIVE");
    }
    section(
        script,
        "def emz_decode(",
        "def frame_size(",
        r#"def emz_decode(d, label, limit):
    try: return _scan_data('decomp', d, op='emz', label=str(label), limit=limit)[1]
    except ValueError as e: red(str(e))


"#,
    )
}
