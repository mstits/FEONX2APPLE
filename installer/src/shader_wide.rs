//! Route both storage passes through the in-process shader library.
//! Skip the bridge entirely for sources that cannot contain eligible loads.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let at = script
        .find("from collections import Counter, defaultdict")
        .context("Missing storage pass imports")?;
    script.replace_range(
        at..,
        r#"import dmsh_abi as abi


def wide_loads(msl):
    if ' >> uint(2)' not in msl or 'const device ' not in msl:
        return msl
    out = _feo_shader('wide', 'wide_loads', msl=msl, bank=abi.SBLEN_BANK)
    return msl if out is None else out


def constant_reads(msl, read_only, mode='fp'):
    if mode in ('', 'off', '0') or not read_only or 'const device ' not in msl:
        return msl
    out = _feo_shader('wide', 'constant_reads', msl=msl, read_only=list(read_only), mode=mode)
    return msl if out is None else out
"#,
    );
    Ok(())
}
