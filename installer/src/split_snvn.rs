//! Keep existing generator and stage-tuple interfaces. The chunk walk
//! borrows the archive, and program records share one decoded byte buffer.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(script, "SNVN_STREAM = ", "def rfrm_order(d, o):", "")?;
    section(
        script,
        "def rfrm_chunks(d, a, b, e=None):",
        "def snvn_shaders(d, label, *, nvn2=None):",
        r#"def _snvn_data(d, a, b, e, **fields):
    try: return _scan_data('snvn', d, start=a, end=b, order=e, **fields)
    except ValueError as err:
        if str(err).startswith('unpack_from requires '): raise struct.error(str(err)) from None
        red(str(err))

def rfrm_chunks(d, a, b, e=None):
    rows, _ = _snvn_data(d, a, b, e, op='chunks')
    for start, end, order in rows:
        yield d[start-24:start-20], start, end, order

def snvn_records(d, a, b, label, e='>', *, nvn2=False):
    rows, raw = _snvn_data(d, a, b, e, op='records', label=str(label), nvn2=bool(nvn2))
    return [(offset, [(raw[c:end], raw[k:stop]) for c,end,k,stop in stages]) for offset, stages in rows]

"#,
    )
}
