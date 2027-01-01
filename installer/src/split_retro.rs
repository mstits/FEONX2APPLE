//! Retain the shared SNVN stage validator, LZ4 and Oodle callbacks.
//! Resources are slices of the input or a bounded batch of decoded forms.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def retro_main_forms(d, label):",
        "NLG_DICT = ",
        r#"def retro_main_forms(d, label):
    return [stage for name, data in _retro_parts('forms', d, label) for stage in snvn_shaders(data, name)]

def rfrm_shaders(d, label):
    if d[0x14:0x18] != b'PACK': return snvn_shaders(d, label)
    return [stage for name, data in _retro_parts('pack', d, label) for stage in snvn_shaders(data, name)]

GFPAK = b'GFLXPACK'

def gfpak_members(d, label):
    yield from _retro_parts('gfpak', d, label)

def _retro_parts(mode, d, label):
    start = 0
    while start is not None:
        (rows, start, error), raw = _scan_data('retro', d, mode=mode, label=label, start=start)
        for name, at, size, codec, expected in rows:
            data = (raw if codec == 1 else d)[at:at+size]
            if codec == 2: data = lz4_block(data, expected, where=label+name)
            elif codec == 3: data = oodle(data, expected)
            if expected is not None and len(data) != expected:
                red(f'{label}{name}: {len(data):#x} bytes, the entry says {expected:#x}')
            yield name, data
        if error:
            if error.startswith('unpack_from requires'): raise struct.error(error)
            if error.startswith('Python int too large'): raise OverflowError(error)
            if error.startswith('zlib: '): raise zlib.error(error[6:])
            if error.startswith('zstd: '): raise zstd_mod().ZstdError(error[6:])
            red(error)

"#,
    )
}
