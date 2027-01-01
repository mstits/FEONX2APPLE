//! The archive indexers retain only mapped ranges. Preserve the common
//! shader validators and decoders, including legacy v0.4 Zstandard packs.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def vfs2_shaders(d, label):",
        "PAK2 = b",
        r#"def _archive_data(op, d, label, **fields):
    try: return _scan_data('archives', d, op=op, label=label, **fields)
    except ValueError as e: red(str(e))


def _archive_error(stream, where, budget):
    # Only replay failed ranges for CPython's detailed zlib error.
    try: zlib.decompressobj().decompress(stream, budget)
    except zlib.error as e:
        red(f'{where} ({e})' if budget == 0x24 else f'{where}: {e}')
    red(where)


def _archive_shaders(d, label, op):
    (members, error), _ = _archive_data(op, d, label)
    out = []
    for where, kind, start, size, arg in members:
        end = start + size
        if kind == 'error':
            with memoryview(d)[start:end] as stream: _archive_error(stream, where, arg)
        if kind == 'nvn':
            body = inflate_exact(d, start, size, arg, where)
            out.extend(contiguous_shaders(body, where, 'RAW'))
            continue
        if kind == 'rsc':
            length, zipped, decoded = arg
            asset = d[start:end] if length is None else inflate_exact(d, start, size, length, where)
            body = inflate_exact(asset, 32, len(asset)-32, decoded, where) if zipped else asset[32:]
            if body[:4] != GLSLC_MAGIC: continue
            if len(body) < 0x48 or glslc_layout(body, 0)[0] != len(body):
                red(f'{where}: GLSLC output does not fill the RSC0 payload')
            out.extend(glslc_shaders(body, where, offsets=(0,)))
            continue
        if kind == 'pack':
            with memoryview(d)[start:end] as frame: body = vfs_pack(frame, arg, where)
        elif kind == 'zstd':
            with memoryview(d)[start:end] as frame:
                try: body = zstd_block(frame, arg)
                except zstd_mod().ZstdError as e: red(f'{where}: invalid VFS3 zstd frame ({e})')
        elif kind == 'vfs_z':
            source = f'{label}: VFS2 shader entry {where[len(label)+1:]}'
            with memoryview(d)[start+4:end] as frame:
                failed, body = _archive_data(kind, frame, source, decoded=arg)
                if failed: _archive_error(frame, source+' failed to inflate', failed)
        else:
            body = bytes(d[start:end]) if op == 'vfs' else d[start:end]
            if kind == 'inverse': body = body.translate(_VFS2_INV)
        out.extend(glslc_shaders(body, where, need=kind != 'pack'))
    if error: red(error)
    return out


def vfs2_shaders(d, label):
    return _archive_shaders(d, label, 'vfs')


"#,
    )?;
    section(
        script,
        "def gdat_shaders(d, label):",
        "def scan_blob(",
        r#"def gdat_shaders(d, label):
    if len(d) < 8: struct.unpack_from('<I', d, 4)  # retain struct.error on a short header
    return _archive_shaders(d, label, 'gdat')


def pak2_resource_head(d, offset, size, compressed, label):
    with memoryview(d)[offset:offset+size] as frame:
        failed, head = _archive_data('head', frame, label, compressed=bool(compressed))
        if failed: _archive_error(frame, label+': invalid zlib entry', failed)
        return head


def pak2_shaders(d, label):
    return _archive_shaders(d, label, 'pak2')


"#,
    )
}
