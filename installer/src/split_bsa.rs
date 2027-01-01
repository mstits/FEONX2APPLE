//! Read only material members selected by the Rust index readers. Python
//! retains ownership of bounded RomFS mappings and LZ4 frame decoders.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def bsa_shaders(path, label):",
        "KTGL_DATABIN = ",
        r#"def bsa_shaders(path, label):
    return _effect_members('bsa', path, label)

PPKG2 = b'PPKG\x02\0\0\0'
BPAK_SHADER = struct.pack('<4s3I', b'BPAK', 1, 2, 1)

def ppkg_shaders(path, label):
    return _effect_members('ppkg', path, label)

def bpak_shaders(path, label):
    return _effect_members('bpak', path, label)

def _effect_read(op, data, label, **fields):
    try: return _scan_data('bsa', data, op=op, label=label, **fields)[0]
    except ValueError as e: red(str(e))

def _effect_sections(op, data, label, **fields):
    return [(name, st, data[c:c+nc], data[k:k+nk])
            for name, st, c, nc, k, nk in _effect_read(op, data, label, **fields)]

def pfx_shaders(data, label):
    return _effect_sections('pfx', data, label)

def _effect_members(kind, path, label):
    from contextlib import nullcontext
    from romfs import mmap
    found = []
    with open(path, 'rb') as f:
        source = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) if f.seek(0, 2) else nullcontext(b'')
        with source as d:
            rows, error = _effect_read(kind, d, label)
            for where, at, stored, raw in rows:
                data = d[at:at+stored]
                if kind == 'bpak':
                    try: data = lz4_block(data, raw, check_size=False)
                    except ValueError as e: red(f'{where}: invalid BPAK LZ4 block: {e}')
                    found.extend(_effect_sections('sbc', data, where, raw=raw))
                    continue
                if raw is not None:
                    import lz4.frame
                    z = lz4.frame.LZ4FrameDecompressor()
                    try: data = z.decompress(data, max_length=raw + 1)
                    except (RuntimeError, OverflowError) as e:
                        if kind == 'bsa': raise
                        red(f'{where}: invalid PPKG LZ4 frame: {e}')
                    if kind == 'bsa':
                        if len(data) != raw or not z.eof or z.unused_data: red(f'{where}: invalid BSA LZ4 member')
                    elif not z.eof or z.unused_data: red(f'{where}: PPKG member must contain exactly one LZ4 frame')
                    elif len(data) != raw: red(f'{where}: PPKG member length does not match its index')
                found.extend(fxp_shaders(data, where) if kind == 'bsa' else pfx_shaders(data, where))
            if error: red(error)
    return found

"#,
    )
}
