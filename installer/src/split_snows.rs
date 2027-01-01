//! Retain the shared RT metadata parser, file scheduling and Oodle reader.
//! Rust scans the in-memory BERG slices and WEST package directories.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def snowdrop_wrapped(d, label):",
        "def snowdrop_sdf_jobs(files, heads):",
        r#"def _snowdrop(op, data, label='', **fields):
    try:
        return _scan_data('snows', data, op=op, label=label, **fields)
    except ValueError as e:
        msg = str(e)
        if msg == 'index out of range': raise IndexError(msg) from None
        if msg.startswith('unpack_from requires '): raise struct.error(msg) from None
        if op in ('sequence', 'block'): raise
        if msg == 'Invalid PACx magic': raise KeyError(bytes(data[:8])) from None
        if msg.startswith('zlib: '): raise zlib.error(msg[6:]) from None
        if msg.startswith('zstd: '): raise zstd_mod().ZstdError(msg[6:]) from None
        red(msg)


def snowdrop_wrapped(d, label):
    rows, raw = _snowdrop('wrapped', d, label)
    pos = 0
    for start, end, length in rows:
        yield start, end, raw[pos:pos+length]
        pos += length


def _snowdrop_shaders(op, d, label):
    rows, raw = _snowdrop(op, d, label)
    out, pos = [], 0
    for where, at, st, nc, nk in rows:
        ctl, code = raw[pos:pos+nc], raw[pos+nc:pos+nc+nk]
        pos += nc + nk
        if st != 'rt' or not check(where, st, ctl, code): out.append((f'{where}:{at:#x}', st, ctl, code))
    return out


def snowdrop_objects(raw, where):
    return _snowdrop_shaders('objects', raw, where)


def snowdrop_sdf_toc(path, label):
    with open(path, 'rb') as f: rows, _ = _snowdrop('toc', f.read(), label)
    by_pkg = {}
    for pkg, off, rsize, csize, ctype, blocks, name in rows:
        by_pkg.setdefault(pkg, []).append((off, rsize, csize, ctype, tuple(blocks), name))
    return by_pkg


"#,
    )?;
    section(
        script,
        "            if raw[:4] == SNOWDROP_NVN2:",
        "SNOWDROP_CACHE = ",
        "            found.extend(_snowdrop_shaders('indexed', raw, where))\n\n\n",
    )?;
    section(
        script,
        "def snowdrop_zlib(d, label):",
        "SNOWDROP_LZ4_MAGIC = ",
        "def snowdrop_zlib(d, label):\n    return _snowdrop_shaders('zlib', d, label)\n\n\n",
    )?;
    section(
        script,
        "def lz4_sequence_length(d, pos, n):",
        "NEEDLE = ",
        r#"def lz4_sequence_length(d, pos, n):
    return tuple(_snowdrop('sequence', d, pos=pos, n=n)[0])


def snowdrop_lz4_block(d, pos, size, *, prefix=False):
    return _snowdrop('block', d, pos=pos, size=size, prefix=prefix)


def snowdrop_lz4_shaders(d, label):
    return _snowdrop_shaders('lz4', d, label)


def snowdrop_shaders(d, label, wrapped=True):
    return _snowdrop_shaders('scan' if wrapped else 'records', d, label)


"#,
    )?;
    section(
        script,
        "def needle_shaders(d, label, offsets=None):",
        "PACX4_ROOTS = ",
        r#"def needle_shaders(d, label, offsets=None):
    rows, _ = _snowdrop('needle', d, label, offsets=None if offsets is None else list(offsets))
    out = []
    for h, at, st, c, nc, k, nk in rows:
        ctl, code = d[c:c+nc], d[k:k+nk]
        if st == 'rt' and (why := check(label, st, ctl, code)):
            red(f'{label} NEEDLE @{h:#x}: NVN section at {at:#x}: {why}')
        out.append((f'{label}#NEEDLE@{at:#x}', st, ctl, code))
    return out


"#,
    )?;
    section(
        script,
        "def pacx4_unchunk(d, at, chunks, n, where):",
        "IDRK, PDRK = ",
        r#"def pacx4_unchunk(d, at, chunks, n, where):
    return _snowdrop('unpack', d, where, at=at, chunks=list(chunks), size=n)[1]


PACX402 = b'PACx402L'
def pacx402_outer(d):
    if bytes(d[:8]) != PACX402: return None
    row, _ = _snowdrop('outer', d)
    if row is not None: return *row[:3], list(map(tuple, row[3]))


def pacx4_parts(d, label):
    rows, raw = _snowdrop('parts', d, label)
    out, pos = [], 0
    for name, size in rows:
        out.append((name, raw[pos:pos+size]))
        pos += size
    return out


"#,
    )
}
