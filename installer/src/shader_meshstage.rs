//! One call lowers a complete task or mesh stage. Pass Metal binding slots,
//! payload limits and scratch layout from the host's pinned header.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def sph_outputs(sph):")
        .context("Missing mesh attributes")?;
    ensure!(
        script[start..].contains("def to_stage(msl, i, reads=None):"),
        "Missing mesh lowering"
    );
    script.truncate(start);
    *script = script.replace("import re\n", "");
    script.push_str(r#"_MESH_ABI = {k: v for k, v in abi.VALUES.items() if k.startswith('MESH_')}


def sph_outputs(sph):
    return list(map(tuple, _feo_shader('meshstage', 'outputs', header=list(sph[:0x46]))))


def sph_system(sph):
    return _feo_shader('meshstage', 'system', header=list(sph[:0x36]))


def info(ctl, area):
    # The build passes records directly to the Rust job planner. Diagnostic
    # callers of this helper need only the two compact output maps.
    at = struct.unpack_from('<I', ctl, 0x64)[0] if len(ctl) > 0x68 and ctl[0x68] & 0x80 else 0
    fields = _feo_shader('meshstage', 'info', ctl=list(ctl[:0x69]),
                         vertex=list(area[:0x46]), other=list(area[at:at+0x46]) if at else [])
    if fields['kind'] == 'ms':
        for key in ('vertex', 'primitive'): fields[key] = list(map(tuple, fields[key]))
    return fields


def memory(i):
    return tuple(_feo_shader('meshstage', 'memory', info=i, abi=_MESH_ABI))


def own_shared(code):
    ops = bytearray(2 * (len(code) // 16))
    ops[::2], ops[1::2] = code[:len(ops)*8:16], code[1:len(ops)*8:16]
    return _feo_shader('meshstage', 'shared', ops=list(ops))


def pixel_reads(sph):
    return _feo_shader.reads(sph)


def _device(msl):
    return _feo_shader('meshstage', 'device', msl=msl)


def to_stage(msl, i, reads=None):
    src, error, spill, prim = _feo_shader('meshstage', 'stage', msl=msl, info=i, reads=reads, abi=_MESH_ABI)
    if spill: i['spill'] = 1
    if prim: i['prim'] = 1
    if error: raise ValueError(error)
    return src
"#);
    Ok(())
}
