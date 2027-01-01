//! Preserve the pinned worker's (source, count) API. A null result borrows
//! the caller's unchanged source, avoiding a second copy over the bridge.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("# A discarded path writes no outputs.")
        .context("Missing discard rewrites")?;
    for name in [
        "discard_outputs",
        "discard_unify",
        "discard_late",
        "blend_zero",
    ] {
        ensure!(
            script[start..]
                .matches(&format!("def {name}(msl):"))
                .count()
                == 1,
            "Unexpected fragment rewrite {name}"
        );
    }
    script.replace_range(
        start..,
        r#"def _feo_discard(action, msl):
    if 'discard_fragment();' not in msl: return msl, 0
    result = _feo_shader('discard', action, msl=msl)
    return (msl, 0) if result is None else tuple(result)

def discard_outputs(msl):
    return _feo_discard('discard_outputs', msl)

def discard_unify(msl):
    return _feo_discard('discard_unify', msl)

def discard_late(msl):
    return _feo_discard('discard_late', msl)

# Resolve the static ABI once. Only per-shader channel statements vary.
_FEO_BLEND = BLEND_ZERO % (
    (1 << abi.BLEND_ZERO_BITS) - 1, (1 << abi.BLEND_ROUND_BITS) - 1,
    abi.ROUND_F16, abi.ROUND_8, abi.ROUND_16, abi.BLEND_ZERO_FC, abi.BLEND_ROUND_FC,
    abi.BLEND_FC_DYNAMIC, abi.BLEND_FC_DYNAMIC, '%s')

def blend_zero(msl):
    if '[[color(' not in msl or 'dm_blend0(' in msl: return msl, 0
    result = _feo_shader('discard', 'blend_zero', msl=msl, slot=abi.BLEND_BUFFER,
                         bits=abi.BLEND_ZERO_BITS, rounding=abi.BLEND_ROUND_BITS,
                         param=BLEND_ZERO_PARAM)
    if result is None: return msl, 0
    before, fields, after, count = result
    return before + (_FEO_BLEND % fields) + after, count
"#,
    );
    Ok(())
}
