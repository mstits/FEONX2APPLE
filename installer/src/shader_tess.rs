//! Retain the pinned MSL subdivision kernel shared with the host. Register
//! its text once, then delegate each complete shader to the Rust pass.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let (header, _) = script
        .split_once("def mode_bits(mode):")
        .context("Missing tessellation mode boundary")?;
    let imports = "import re\nimport struct\n\nimport dmsh_ampere";
    ensure!(
        header.contains(imports) && header.contains("TESS_MSL = "),
        "Missing tessellation kernel"
    );
    let mut source = header.replace(imports, "import os\nimport struct");
    source.push_str(r#"_feo_shader('tess', 'kernel', msl=TESS_MSL, layout=[
    CP_SLOTS, PATCH_SLOTS, CAPTURE_WORDS, CP_BUFFER, INFO_BUFFER, INDEX_BUFFER, CAPTURE_BUFFER,
    TESS_M_MODE, TESS_M_SPACING, TESS_M_WINDING, TESS_M_POINT])


def _tess(action, **fields):
    result = _feo_shader('tess', action, **fields)
    if isinstance(result, dict):
        if 'key' in result: raise KeyError(result['key'])
        if 'unpack' in result: raise struct.error(f"unpack requires a buffer of {result['unpack']} bytes")
        code = result['errno']
        raise OSError(code, os.strerror(code), fields['path'])
    return result


def mode_bits(mode):
    return _tess('bits', mode=mode)


def mode_bits_mask(mode):
    return tuple(_tess('mask', mode=mode))


def resolve_mode(ds_md, ds_mask, hs_md=0, hs_mask=0):
    return _tess('resolve', fields=[ds_md, ds_mask, hs_md, hs_mask])


def control_mode(ctl, stage='ds'):
    pairs = _tess('control', ctl=list(ctl[:0x748]), shader=stage)
    return None if pairs is None else dict(pairs)


def spirv_io(path):
    rows = _tess('io', path=os.fsdecode(path))
    return {key: dict(storage=storage, location=location, patch=patch, builtin=builtin)
            for key, storage, location, patch, builtin in rows}


def hull(src, spv, mode=None):
    out, facts = _tess('hull', src=src, path=os.fsdecode(spv), mode=mode)
    return out, dict(facts)


def domain(src, spv, mode):
    out, facts = _tess('domain', src=src, path=os.fsdecode(spv), mode=mode)
    return out, dict(facts)
"#);
    *script = source;
    Ok(())
}
