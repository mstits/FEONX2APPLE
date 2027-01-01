//! Preserve the splitter's format callbacks and the standalone GLSLC reader.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def noire_wad_shaders(d, label):",
        "def glslc_stage(ctl, code):",
        r#"def noire_wad_shaders(d, label):
    return _material_rows('wad', d, label)

def noire_vfp_shaders(d, label):
    return _material_rows('vfp', d, label)

RENDERDRAGON_MATERIAL = struct.pack('<Q', 0x0A11DA1A)

def renderdragon_nvn_material(d, label):
    return _material_rows('bgfx', d, label)

def _material_rows(op, d, label):
    try: rows, _ = _scan_data('noire', d, op=op, label=label)
    except ValueError as e: red(str(e))
    return [(name, st, d[c:c+nc], d[k:k+nk]) for name, st, c, nc, k, nk in rows]


"#,
    )?;
    section(
        script,
        "def parc_shaders(data, label):",
        "def bl_shader_archive(data, image, label):",
        r#"def parc_shaders(data, label):
    (magic, ranges, error), _ = _scan_data('noire', data, op='parc', label=label)
    if not magic: return glslc_shaders(data, label)
    stages = {}
    for start, end in ranges:
        entries = glslc_shaders(data[start:end], f'{label}@{start:#x}')
        if len(entries) != 1 or entries[0][1] in stages: red(f'{label}: invalid {magic} program stages')
        _, stage, ctl, code = entries[0]
        stages[stage] = (f'{label}#GLSLC@0x0#var', stage, ctl, code)
    if error: red(error)
    return list(stages.values())


"#,
    )
}
