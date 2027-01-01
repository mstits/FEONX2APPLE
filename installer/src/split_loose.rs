//! Preserve DBX, YCD and GLSLCOBJ entry points, including the native
//! UnicodeDecodeError from YCD names and the original byte-slice types.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def dbx_shaders(d, label):",
        "def noire_wad_shaders(",
        r#"def dbx_shaders(d, label):
    return _loose_shaders(d, label, 'dbx')

def _loose_shaders(d, label, op):
    try: rows, _ = _scan_data('loose', d, label=label, op=op)
    except ValueError as e: red(str(e))
    if isinstance(rows, dict):
        p, size = rows['utf8']
        d[p:p+size].decode('utf-8')
    return [(label+suffix, st, d[c:c+nc], d[k:k+nk]) for suffix,st,c,nc,k,nk in rows]


"#,
    )?;
    section(
        script,
        "def ycd_shaders(data, label):",
        "HBH1 = ",
        r#"def ycd_shaders(data, label):
    return _loose_shaders(data, label, 'ycd')

def glslcobj_shaders(data, label):
    return _loose_shaders(data, label, 'object')


"#,
    )
}
