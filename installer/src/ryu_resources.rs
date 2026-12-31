//! Keep the shader builder API while decoding a complete argument buffer
//! through the in-process Rust library. The adapter also preserves standalone
//! helper entry points used by pool rewriting and upstream diagnostics.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "def decode_tex(name):",
            "def pool_fallback(name):",
            r#"_feo_shader('ryu_resources', 'verify', abi=abi.VALUES)


def _resource(action, **fields):
    return _feo_shader('ryu_resources', action, **fields)


def _pair(v):
    return None if v is None else tuple(v)


def decode_tex(name):
    return _pair(_resource('texture', name=name))


def const_sampler(name):
    return _resource('constant', name=name)


def decode_ubo_tex(name):
    v = _resource('uniform', name=name)
    return None if v is None else tuple(map(_pair, v))


def decode_ubo_samp_id(name):
    v = _resource('raw', name=name)
    return None if v is None else tuple(map(_pair, v))


def decode_ubo_img(name):
    return _pair(_resource('image', name=name))


def decode_push_img(name):
    return _resource('push', name=name)


def buffer_image_bias(name, res):
    return _resource('bias', name=name, res=res)


def buffer_bias_entries(res):
    return _resource('entries', res=res)


def c2_array(name, ty):
    return _pair(_resource('array', name=name.removesuffix('Smplr'), ty=ty))


"#,
        ),
        (
            "def c2_slot_array(name, ty, res):",
            "def pool_row_fetch(name):",
            r#"def c2_slot_array(name, ty, res):
    return _resource('slots', name=name, ty=ty, res=res)


"#,
        ),
        (
            "def reflect(key, stage, msl, res):",
            "DRV_FILL = ",
            r#"def reflect(key, stage, msl, res):
    if 'struct spvDescriptorSetBuffer0' not in msl: return []
    rows = _resource('reflect', key=str(key), compute=stage == 'cs', base=SSBO.get(stage),
                     helpers=dmsh_geometry.HELPERS, msl=msl, res=res)
    return list(map(dict, rows))


def gptr_sites(stage, res):
    return _resource('sites', base=SSBO.get(stage), res=res)


"#,
        ),
    ] {
        let at = script
            .find(start)
            .with_context(|| format!("Missing resource function {start}"))?;
        let length = script[at..]
            .find(end)
            .with_context(|| format!("Missing resource boundary {end}"))?;
        script.replace_range(at..at + length, replacement);
    }
    Ok(())
}
