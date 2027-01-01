//! Adapt the archive and single-stage readers in nxnative's shader_split.py.
//! Keep the callback for the common GLSLC program scanner.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def saber_sdc_blocks(d, label, combined):",
        "def saber_sdc_kind(name):",
        r#"def saber_sdc_blocks(d, label, combined):
    for block in _mt('sdc-index', d, label, combined=combined)[0]:
        yield block[0], _mt('sdc-block', d, label, block=block)[1]

"#,
    )?;
    section(
        script,
        "def saber_sdc_shaders(d, label, combined):",
        "def zip_jobs(files, parts=64):",
        r#"def saber_sdc_shaders(d, label, combined):
    out = []
    for block in _mt('sdc-index', d, label, combined=combined)[0]:
        out.extend(_mt_rows('sdc-block', d, label, block=block, scan=True))
    if not out: red(f'{label}: no NVN shader records in the cache')
    return out

def viper_shader(d, label):
    return _mt_rows('viper', d, label)

CIVBSF = b'CIVBSF\0\0'

def civbsf_shaders(d, label):
    return _mt_rows('civ', d, label)

def octane_shader(d, label):
    return _mt_rows('octane', d, label)

"#,
    )?;
    section(
        script,
        "def pgdat_members(d, label):",
        "FALCOM_PKA = ",
        r#"def pgdat_members(d, label):
    rows, _ = _mt('pgdat', d, label)
    if rows is not None: return [(name, d[at:at+n]) for name, at, n in rows]

def _mt_error(message):
    if message.startswith('unpack_from requires'): raise struct.error(message)
    if message.startswith('Python int too large'): raise OverflowError(message)
    if message.startswith('zstd: '): raise zstd_mod().ZstdError(message[6:])
    red(message)

def _mt(mode, d, label, **options):
    try: return _scan_data('mt', d, mode=mode, label=label, **options)
    except ValueError as e: _mt_error(str(e))

def _mt_rows(mode, d, label, **options):
    rows, decoded = _mt(mode, d, label, **options)
    if rows is None: return None
    src, out = decoded or d, []
    for row in rows:
        if isinstance(row, str): red(row)
        name, st, c, nc, *rest = row
        if st is None:
            out.extend(glslc_shaders(src[c:c+nc], name))
            continue
        k, nk = rest
        out.append((name, st, src[c:c+nc], src[k:k+nk]))
    return out

def pg_shader(d, label):
    return _mt_rows('pg', d, label, stage=PG_STAGES[d[:4]])

def pg_sized_shader(d, label):
    return _mt_rows('pg-sized', d, label)

MTARC, MTSPK = b'ARC\0', b'SPK\0'
SCNE = b'SCNE'
LZ4_FRAME_MAGIC = bytes.fromhex('04224d18')

def _mt_members(mode, d, label):
    cursor = None
    while True:
        (rows, cursor, error), decoded = _mt(mode, d, label, cursor=cursor)
        for name, at, size, packed in rows:
            yield name, (decoded if packed else d)[at:at+size]
        if error: _mt_error(error)
        if cursor is None: return

def mtarc_members(d, label):
    yield from _mt_members('arc', d, label)

def mtspk_headed(d, c):
    return _mt('headed', d, '', c=c)[0]

def mtspk_headed_shaders(d, label):
    return _mt_rows('spk-headed', d, label)

def mtspk_shaders(d, label):
    return _mt_rows('spk', d, label)

def mtarc_shaders(d, label, out):
    for path, m in mtarc_members(d, label):
        if m[:4] == MTSPK: out.extend(mtspk_shaders(m, f'{label}#{path}'))

def bea_members(d, label):
    yield from _mt_members('bea', d, label)

"#,
    )?;
    // These object probes run for every unrecognized blob. Share one FFI
    // call and keep the original DAT, object, binding, Viper, Octane, NVN order.
    section(
        script,
        "    if d[:4] in PG_STAGES and len(d) >= 0x18",
        "    if d[:4] == b'RYHP':",
        "    if len(d) >= 12 and (shaders := _mt_rows('object', d, label, stage=PG_STAGES.get(d[:4]))): out.extend(shaders); return\n",
    )
}
