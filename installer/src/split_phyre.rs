//! Adapt the existing tuple and generator interfaces for the NVN readers.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def tfxo_shaders(d, label):",
        "RFRM, SNVN, NVN2 = ",
        r#"def tfxo_shaders(d, label):
    return contiguous_shaders(d, label, 'TFXO')

def contiguous_shaders(d, label, tag):
    return _phyre_rows('contiguous', d, label, tag=tag)

def _phyre_error(message):
    if message.startswith('zlib: '): raise zlib.error(message[6:])
    if message.startswith('unpack_from requires'): raise struct.error(message)
    red(message)

def _phyre_data(mode, d, label, **options):
    try: return _scan_data('phyre', d, mode=mode, label=label, **options)
    except ValueError as e: _phyre_error(str(e))

def _phyre_rows(mode, d, label, **options):
    rows, raw = _phyre_data(mode, d, label, **options)
    src = raw or d
    return [(name, st, src[c:c+nc], src[k:k+nk]) for name,st,c,nc,k,nk in rows]

def tfxo_streams(d, label):
    return _phyre_rows('tfxo', d, label)

"#,
    )?;
    section(
        script,
        "def sumo_members(d, label):",
        "KIT = b'kit!'",
        r#"def sumo_members(d, label):
    rows, raw = _phyre_data('mux', d, label)
    for row in rows:
        if isinstance(row, str): _phyre_error(row)
        name, start, size = row
        yield name, raw[start:start+size]

def sumo_program(d, base, size, co, ko, cn, kn, label, stage=None):
    return _phyre_rows('program', d, label, ranges=[base,size,co,ko,cn,kn], stage=stage)[0]

def sumo_shaders(d, label, sumo_offsets=None, nvnsh_offsets=None):
    return _phyre_rows('sumo', d, label, sumo=None if sumo_offsets is None else list(sumo_offsets),
                       nvnsh=None if nvnsh_offsets is None else list(nvnsh_offsets))

def nvn_loose_spans(d):
    row, _ = _phyre_data('spans', d, '')
    if row is not None: return tuple(row)

def nvn_loose(d, label):
    return _phyre_rows('loose', d, label)

"#,
    )?;
    section(
        script,
        "def length_prefixed_code(d):",
        "def adjacent_shader(d, c, start=0, end=None, require_compute_exit=False):",
        r#"def length_prefixed_code(d):
    return _phyre_data('prefix', d, '')[0]

def phyre_cluster_shaders(d, label):
    return _phyre_rows('cluster', d, label)

def phyre_shaders(d, label):
    return _phyre_rows('phyre', d, label)

"#,
    )
}
