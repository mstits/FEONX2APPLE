//! Unreal Engine 3 shader caches. Keep the existing host decoder and the
//! shared buffer views alive in Python. The Rust scanner owns record layout,
//! compact expansion, DNBC decompression and all offsets into those views.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def ue3_body(d, label):",
        "def ue3_shared_cache(d, path, rel):",
        r#"def _ue3(op, d, label, **fields):
    try: return _scan_data('ue3', d, op=op, label=label, **fields)
    except ValueError as e: red(str(e))

def ue3_body(d, label):
    start = ue3_chunk_start(d)
    if start < 0: return d
    (blocks, error), _ = _ue3('chunks', d, label, start=start)
    use_lz4, out = d.startswith(UE3_LZ4_PACKAGE), [d[:start]]
    for i, k, o, c, u, is_zlib in blocks:
        blk = d[o:o+c]
        if c == u: decoded = blk
        elif use_lz4: decoded = lz4_block(blk, u, where=label)
        elif is_zlib: decoded = zlib.decompress(blk)
        elif i == k == 0 and u <= 0x20000:
            try: candidate = lz4_block(blk, u)
            except ValueError: candidate = b''
            decoded = candidate if candidate.startswith(UE3_LZ4_PACKAGE) else oodle(blk, u)
        else: decoded = oodle(blk, u)
        if len(decoded) != u: red(f'{label}: chunk at {i:#x} block {k} decoded to {len(decoded)} bytes, expected {u}')
        if i == k == 0: use_lz4 = decoded.startswith(UE3_LZ4_PACKAGE)
        out.append(decoded)
    if error: red(error)
    return b''.join(out)

def ue3_compact_build(region, meta):
    if len(meta) < 16: struct.unpack_from('<4I', meta)
    nc, data = _ue3('build', bytes(region) + bytes(meta[:0x50]), '', size=len(region))
    if nc: return data[:nc], data[nc:]

def _ue3_rows(op, d, label):
    rows, data = _ue3(op, d, label)
    src = data or d
    return [(name, st, src[c:c+nc], src[k:k+nk]) for name, st, c, nc, k, nk in rows]

def ue3_compact_shaders(d, label):
    return _ue3_rows('compact', d, label)

def ue3_dnbc_shaders(d, label):
    return _ue3_rows('dnbc', d, label)

def ue3_shaders(d, label):
    return _ue3_rows('shaders', d, label)

def ue3_shared_buffers(d, label):
    (c, nc, k, nk), _ = _ue3('buffers', d, label)
    data = memoryview(d)
    return data[c:c+nc], data[k:k+nk]

def ue3_shared_shaders(d, label, controls, codes):
    out = []
    for where, c, nc, k, nk in _ue3('shared', d, label)[0]:
        ctl, code = bytes(span(controls, c, nc, where)), bytes(span(codes, k, nk, where))
        st = glslc_stage(ctl, code)
        why = check(where, st, ctl, code) if st else 'no shader stage in the referenced sections'
        if why: red(f'{where}: {why}')
        out.append((where, st, ctl, code))
    return out

"#,
    )
}
