//! The native readers return ranges into the original RomFS mapping. Keep
//! the splitter's bounded codec calls and GLSLC entry points.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "BND2_LAYOUTS = ",
        "UE_TAG ={'SV':",
        r#"SHARC = b'RAHS'
HEAPS_CACHE = 'shaders.cache.nx'
HVP6 = b'\0\0\x06\0\0\0\0\0'
GODOT_PCK3 = b'GDPC\x03\0\0\0'
GODOT_NVN_VARIANT = b'GRSC\x02\0\0\0NVNC\x02\0\0\0'

def _godot(mode, data, label='', **fields):
    try: return _scan_data('godot', data, mode=mode, label=label, **fields)[0]
    except ValueError as e: red(str(e))

def _archive_ranges(mode, data, label, **fields):
    rows, error = _godot(mode, data, label, **fields)
    yield from rows
    if error: red(error)

def bnd2_resources(d, label):
    out = []
    for rid, typ, k, start, end, expected, compressed, where in _archive_ranges('bundle', d, label):
        raw = d[start:end]
        if compressed:
            dec = zlib.decompressobj()
            try: raw = dec.decompress(raw, expected + 1)
            except zlib.error as e: red(f'{where}: damaged zlib stream ({e})')
            if not dec.eof or len(raw) != expected: red(f'{where}: incomplete zlib stream or decompressed size differs from declared size {expected}')
        out.append((rid, typ, k, raw))
    return out

def bnd2_shaders(d, label):
    found = []
    for rid, typ, k, r in bnd2_resources(d, label):
        if GLSLC_MAGIC in r: found += glslc_shaders(r, f'{label}/{rid:016x}.{typ:x}.{k}', need=False)
    return found

def sharc_shaders(d, label):
    found = []
    output_limit = 10_000_000
    for where, start, end, size, lc, lp, pb in _archive_ranges('sharc', d, label):
        try:
            filters = [dict(id=lzma.FILTER_LZMA1, dict_size=size, lc=lc, lp=lp, pb=pb)]
            dec = lzma.LZMADecompressor(format=lzma.FORMAT_RAW, filters=filters)
            raw = dec.decompress(d[start:end], max_length=output_limit + 1)
        except (lzma.LZMAError, ValueError) as e:
            red(f'{where}: damaged SHARC LZMA stream ({e})')
        if len(raw) > output_limit: red(f'{where}: SHARC member exceeds the {output_limit:,}-byte decode limit')
        expected, _, _, _ = glslc_layout(raw, 0)
        if raw[:4] != GLSLC_MAGIC or not 0 < expected <= len(raw):
            red(f'{where}: incomplete SHARC GLSLC output ({len(raw)} bytes decoded, {expected} declared)')
        found.extend(glslc_shaders(raw[:expected], where, offsets=(0,)))
    return found

def heaps_pak_files(f):
    header = _godot('head', f.read(12))
    if header is None: return None
    size, start = header
    files = _godot('pak', f.read(size), start=start)
    if files is not None: return [(path, size + 12 + int(offset), n) for path, offset, n in files]

def heaps_shaders(d, label):
    found = []
    for where, start, end in _archive_ranges('comments', d, label):
        found += glslc_shaders(base64.b64decode(d[start:end]), where, need=False)
    if not found: red(f'{label}: no GLSLC output in //BIN= comments')
    return found

def _godot_files(path, label, mode):
    from romfs import mmap
    with open(path, 'rb') as f, ExitStack() as stack:
        data = stack.enter_context(mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)) if f.seek(0, 2) else b''
        for name, start, end, *fields in _archive_ranges(mode, data, label):
            yield name, data[start:end], fields

def hvp_shaders(path, label):
    from forge import lzo1x
    found = []
    for where, body, (size, flags) in _godot_files(path, label, 'hvp'):
        if flags == 1: body = lzo1x(body, size)
        for name, st, c, nc, k, nk in _archive_ranges('effect', body, where, size=size, flags=flags):
            found.append((name, st, body[c:c+nc], body[k:k+nk]))
    return found

def godot_cache_shaders(data, label):
    for where, start, end, raw in _archive_ranges('cache', data, label):
        shader = zstd_block(data[start:end], raw)
        if shader.startswith(GLSLC_MAGIC):
            for _, stage, ctl, code in glslc_shaders(shader, where):
                yield where, stage, ctl, code

def godot_pck_shaders(path, label):
    found = []
    for name, cache, _ in _godot_files(path, label, 'pck'):
        found.extend(godot_cache_shaders(cache, f'{label}/{name}'))
    return found


"#,
    )
}
