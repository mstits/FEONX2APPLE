//! Keep the public GLSLC helpers, including the standalone section reader,
//! range reporting and ray-tracing metadata validation.
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    crate::shader_split::section(
        script,
        "def glslc_layout(d, h):",
        "def parc_shaders(",
        r#"def glslc_layout(d, h):
    return tuple(_scan_data('programs', d, op='layout', h=h)[0])


def glslc_section(d, h, size):
    rows, _ = _scan_data('programs', d, op='section', h=h, size=size)
    if rows is not None: return [(d[c:c+nc], d[k:k+nk]) for c,nc,k,nk in rows]


def _glslc_rows(d, label, rows):
    out = []
    for suffix, st, c, nc, k, nk in rows:
        ctl, code = d[c:c+nc], d[k:k+nk]
        if st == 'rt' and check(label, st, ctl, code): return []
        out.append((label + suffix, st, ctl, code))
    return out


def glslc_program(d, h, size, label):
    return _glslc_rows(d, label, _scan_data('programs', d, op='program', h=h, size=size)[0])


GLSLC_MAGIC = b'\x91\x68\x86\x19'

def glslc_shaders(d, label, need=True, skip=(), ranges=None, offsets=None):
    groups, _ = _scan_data('programs', d, op='scan', skip=list(skip),
                           offsets=None if offsets is None else list(offsets))
    out = []
    for start, end, rows in groups:
        programs = _glslc_rows(d, label, rows)
        out.extend(programs)
        if programs and ranges is not None: ranges.append((start, end))
    if not out and need: red(f'{label}: no GLSLC output')
    return out


"#,
    )
}
