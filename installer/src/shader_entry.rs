//! Keep the pinned shader ABI, helper literals and fragment signature reader.
//! The Rust pass returns extra entries as suffixes where the worker already
//! owns the complete prefix, to avoid round trips of large Metal sources.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def vs_writes(")
        .context("Missing shader entry functions")?;
    let word = script
        .lines()
        .find(|s| s.starts_with("VP_BASE_INSTANCE = "))
        .context("Missing vertex base instance word")?
        .to_owned();
    script.truncate(start);
    script.push_str(&word);
    script.push_str(
        r#"

def _entry(action, src, **args):
    try:
        return _feo_shader('entry', action, msl=src, **args)
    except ValueError as error:
        if str(error).startswith('[RED] '): sys.exit(str(error))
        raise

def vs_writes(src, binds):
    return _entry('vs_writes', src, writes=any(b.get('rw') for b in binds))

def vs_discard(src):
    return _entry('vs_discard', src)

def int_inputs(src):
    return dict(_entry('int_inputs', src))

def vs_init(src):
    return _entry('vs_init', src)

def vs_base_instance(src):
    return _entry('vs_base_instance', src, word=VP_BASE_INSTANCE)

def drop_point_size(src):
    return _entry('drop_point_size', src)

def vs_layer(src):
    return _entry('vs_layer', src)

def layer_out(src):
    return _entry('layer_out', src)

def vs_layer_entry(full, source=None):
    result = _entry('vs_layer_entry', full if source is None else source)
    if result is None: return full, None
    added, loc, comp = result
    return full + added, {'loc': loc, 'comp': comp}

def _viewport_uniform(src, params, value):
    return _entry('_viewport_uniform', src, params=params, value=value)

def vs_viewport_mask(src):
    result = _entry('vs_viewport_mask', src)
    return tuple(result) if result is not None else (src, src)

def vs_depth(src):
    single, suffix = _entry('vs_depth', src)
    return single, single + suffix

_typed = dict(alpha=dmsh_abi.TYPED_ALPHA_FC, logic=dmsh_abi.TYPED_LOGIC_FC,
              dual=dmsh_abi.TYPED_DUAL_FC, depth=dmsh_abi.TYPED_DEPTH_FC)

def fs_uint(src):
    try: e = dmsh_side.entry(src, 'main0')
    except ValueError: e = None
    result = _entry('fs_uint', src, entry=e, var='out', slot=dmsh_abi.ALPHA_BUFFER,
                    buffer=dmsh_abi.LOGIC_BUFFER, first=dmsh_abi.LOGIC_FC,
                    uint=dmsh_abi.UINT_FC, sint=dmsh_abi.SINT_FC, **_typed)
    if result is None: return None
    alpha, logic, generated = result
    return '\n' + (dmsh_alpha.HELPER if alpha else '') + (dmsh_logic.HELPER if logic else '') + generated

def typed_ops(msl):
    return dict(_entry('typed_ops', msl, **_typed))
"#,
    );
    Ok(())
}
