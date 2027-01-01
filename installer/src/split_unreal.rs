//! Adapt the decoded UE4/UE5 record readers. Keep the user's external
//! decoder callback and existing standalone GLSLC dispatch at their call sites.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def ue_inline_shaders(d, label, out):",
        "def arh_entries(d):",
        r#"def _unreal(op, d, label, out, **options):
    (rows, error, frames), data = _scan_data('unreal', d, op=op, label=label, **options)
    for name, stage, c, nc, k, nk, expanded in rows:
        src = data if expanded else d
        out.append((name, stage, bytes(src[c:c+nc]), bytes(src[k:k+nk])))
    if error: red(error)
    return frames

def ue_inline_shaders(d, label, out):
    if d.startswith(GLSLC_MAGIC) and glslc_layout(d, 0)[0] == len(d):
        out.extend(glslc_shaders(d, label, need=False, offsets=(0,)))
    host = _OODLE is not None or (os.environ.get('DM_OODLE_HOST') and os.environ.get('DM_OODLE_MODULES'))
    frames = _unreal('inline', d, label, out, frames=bool(host))
    first = {}
    def proved(row):
        at, n, raw, _ = row
        s = d[at:at+n] if n == raw else oodle_supposed(bytes(d[at:at+n]), raw)
        if s is None or (n == raw and not (uepak.lslg(s) or uepak.sage_record(s))): return False
        first[at] = s
        return True
    for at, n, raw, f in uepak.shader_map_entries(d, proved):
        s = first.pop(at, None)
        if s is None: s = d[at:at+n] if n == raw else oodle(bytes(d[at:at+n]), raw)
        if n != raw or s[:4] != b'LSLG':
            _unreal('entry', s, label, out, at=at, frequency=f)
    for at, n, raw in frames:
        s = oodle_supposed(d[at:at+n], raw)
        if s: _unreal('probe', s, label, out, at=at)

"#,
    )?;
    section(script, "UE_TAG ={'SV':", "def main_imports(img):", "")?;
    section(
        script,
        "def ue_shaders(d, label):",
        "def var_pairs(found):",
        r#"def ue_shaders(d, label):
    out = []
    _unreal('archive', d, label, out)
    return out

"#,
    )
}
