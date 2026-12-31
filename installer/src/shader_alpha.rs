//! Retain the pinned Metal helper and shared ABI for typed and untyped shaders.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def _colour0(")
        .context("Missing alpha output reader")?;
    script.truncate(start);
    script.push_str(
        r#"def _colour0(msl, struct):
    return list(map(tuple, _feo_shader('alpha', 'colour0', msl=msl, ret=struct)))


def refused(msl):
    return _feo_shader('alpha', 'refused', msl=msl, slot=dmsh_abi.ALPHA_BUFFER)


def test(msl, var):
    return _feo_shader('alpha', 'test', msl=msl, var=var, slot=dmsh_abi.ALPHA_BUFFER)


def entry(msl, e):
    return _feo_shader('alpha', 'entry', msl=msl, entry=e, slot=dmsh_abi.ALPHA_BUFFER)
"#,
    );
    Ok(())
}
