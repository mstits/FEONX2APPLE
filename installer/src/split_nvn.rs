//! Keep the splitter's Python entry points and slice types. Rust returns
//! verified offsets relative to the original container or decoded SHN blocks.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def bnsh_shaders(d, base, label):",
        "NXSH_STAGES = ",
        r#"def _nvn_scan(d, label, op, **fields):
    try:
        value, _ = _scan_data('nvn', d, label=label, op=op, **fields)
        if isinstance(value, dict):
            rt = [check(label, 'rt', d[c:c+nc], d[k:k+nk]) for c, nc, k, nk in value['rt']]
            value, _ = _scan_data('nvn', d, label=label, op=op, rt=rt, **fields)
        return value
    except ValueError as e:
        red(str(e))


def _nvn_rows(d, label, rows):
    return [(label+suffix, st, d[c:c+nc], d[k:k+nk]) for suffix, st, c, nc, k, nk in rows]


def bnsh_shaders(d, base, label):
    return _nvn_rows(d, label, _nvn_scan(d, label, 'bnsh', base=base))


def shn_shaders(d, label):
    def block(at):
        off, stored, size = _nvn_scan(d, label, 'block', at=at)
        raw = memoryview(d)[off:off+stored]
        if stored == size: return off, raw
        try: return None, lz4_block(raw, size)
        except ValueError as e: red(f'{label} SHN! block at {at:#x}: {e}')
    mo, meta = block(4)
    if not re.search(b'SHDROUNC', meta): return []
    go, gpu = block(0x24)
    if mo is not None and go is not None:
        rows = _nvn_scan(d, label, 'shn', meta=(mo,len(meta)), gpu=(go,len(gpu)))
        return _nvn_rows(d, label, rows)
    rows = _nvn_scan(b''.join((meta,gpu)), label, 'shn', meta=(0,len(meta)), gpu=(len(meta),len(gpu)))
    return [(label+s, st, meta[c:c+nc] if mo is None else d[mo+c:mo+c+nc],
             gpu[k-len(meta):k-len(meta)+nk] if go is None else d[go+k-len(meta):go+k-len(meta)+nk])
            for s, st, c, nc, k, nk in rows]


def nxsd_shaders(d, label):
    return _nvn_rows(d, label, _nvn_scan(d, label, 'nxsd'))


"#,
    )?;
    section(
        script,
        "def nxsh_shader(d, base, label, strict=True):",
        "def sead_prim_nvn1(d, label):",
        r#"def nxsh_shader(d, base, label, strict=True):
    rows = _nvn_scan(d, label, 'nxsh', base=base, strict=bool(strict))
    return _nvn_rows(d, label, rows)[0] if rows else None


def nxsh_embedded(d, label, offsets=None):
    rows = _nvn_scan(d, label, 'embedded', offsets=None if offsets is None else list(offsets))
    return _nvn_rows(d, label, rows)


def _bahs_pairs(label, pairs):
    BAHS_VAR.update((label+key, label+variation) for key, variation in pairs)


def bahs_shaders(d, label):
    rows, pairs = _nvn_scan(d, label, 'bahs')
    _bahs_pairs(label, pairs)
    return _nvn_rows(d, label, rows)


"#,
    )?;
    section(
        script,
        "def bahs_binary_records(d, region, taken):",
        "DBX = b'SHADERS",
        r#"def bahs_binary_records(d, region, taken):
    result = _nvn_scan(d, '', 'records', region=region, taken=list(taken))
    if result is not None: return list(map(tuple, result[0])), result[1]


def bahs_variations(d, label, taken, recs, o):
    _bahs_pairs(label, _nvn_scan(d, label, 'variations', taken=list(taken), records=recs, start=o))


def mshd_shaders(d, label):
    return _nvn_rows(d, label, _nvn_scan(d, label, 'mshd'))


"#,
    )?;
    section(
        script,
        "def nndxdhsc_shader(d, label):",
        "def glslc_layout(d, h):",
        r#"def nndxdhsc_shader(d, label):
    return _nvn_rows(d, label, _nvn_scan(d, label, 'nndxdhsc'))[0]


def hbh1_shader(d, label):
    return _nvn_rows(d, label, _nvn_scan(d, label, 'hbh1'))[0]


"#,
    )
}
