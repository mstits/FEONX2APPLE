//! Leave RomFS access and the shared GLSLC and shader_binary validators
//! in the splitter. Rust walks the MGFX, XNB, ZXNB and XNZ containers.
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    crate::shader_split::section(
        script,
        "class _Rd:",
        "def rel_targets(img):",
        r#"MGFX = b'MGFX'
XNB_EXTENSIONS = ('.xnb', '.zxnb', '.xnz')


def _effect_data(data, **fields):
    try:
        return _scan_data('effects', data, **fields)
    except ValueError as e:
        if fields['op'] == 'inflate' and str(e).endswith(': invalid DEFLATE stream'):
            # Only replay a failed stream for platform-specific zlib wording.
            z = zlib.decompressobj(15 if fields['xnz'] else -15)
            left = fields['limit'] + 1
            try:
                for pos in range(4 if fields['xnz'] else 0, len(data), 4096):
                    left -= len(z.decompress(data[pos:pos+4096], left))
                    if z.eof or not left: break
            except zlib.error as detail: red(f'{e} ({detail})')
        red(str(e))


def _effect_rows(d, label, offsets, single=False):
    groups, _ = _effect_data(d, op='scan', label=label, single=single,
                             xnb=label.lower().endswith(XNB_EXTENSIONS),
                             offsets=None if offsets is None else list(offsets))
    out = []
    for at, keep, stages, error in groups:
        for i, (vs, start, mid, end) in enumerate(stages):
            where = f'{label} MGFX @{at:#x} shader {i}'
            if mid is None:
                g = glslc_shaders(d[start:end], where, need=False)
                if len(g) != 1: red(f'{where}: {end-start:#x} bytes, not one GLSLC output of one stage')
                _, st, ctl, code = g[0]
            else:
                ctl, code = d[start+4:mid], d[mid+4:end]
                st = sph_stage(code) if code[:4] == GFX_MAGIC else None
            why = check(label, st, ctl, code) if st == ('ps', 'vs')[vs] else f'the SPH stage is {st}, the effect says {("pixel", "vertex")[vs]}'
            if why: red(f'{where}: {why}')
            if keep: out.append((f'{label}#MGFX@{at:#x}#{i}', st, ctl, code))
        if error: red(error)
    return out


def mgfx_effect(d, p, label):
    return _effect_rows(d, label, [p], True) or None


def _xnb_varint(buf, pos):
    return tuple(_effect_data(buf, op='varint', pos=pos)[0])


def _xnb_has_effect_reader(d):
    return _effect_data(d, op='reader')[0]


def mgfx_shaders(d, label, offsets=None):
    return _effect_rows(d, label, offsets)


def deflated_xnb_effect(path, label):
    from romfs import mmap
    size = os.path.getsize(path)
    xnz = path.lower().endswith('.xnz')
    if not size: return None if xnz else b''
    with open(path, 'rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
        valid, body = _effect_data(data, op='inflate', label=label, xnz=xnz,
                                   limit=max(GZIP_FLOOR, NEST * size))
        return body if valid else None


"#,
    )
}
