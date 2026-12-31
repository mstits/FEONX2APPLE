//! Keep the shared ABI, attribution, and CLI while moving the Metal edits into Rust.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("_SUBGROUP = re.compile(")
        .context("Missing Metal workaround patterns")?;
    let end = start
        + script[start..]
            .find("if __name__ == '__main__':")
            .context("Missing Metal workaround CLI")?;
    script.replace_range(
        start..end,
        r#"

def functions(msl):
    return list(map(tuple, _feo_shader('metalwa', 'functions', msl=msl)))


def _helper(name):
    return _feo_shader('metalwa', 'helper', name=name)


def apply(msl, enable=ALL, gate='fc'):
    # Most stages have no subgroup operations. Avoid serializing those sources.
    if not enable or MARK in msl or not any(p in msl for p in ('simd_', 'quad_', 'spvSubgroup', 'dm_mwa_ballot')):
        return msl, dict.fromkeys(enable, 0)
    numbers = list(enable)
    out, counts = _feo_shader('metalwa', 'apply', msl=msl, enable=numbers, gate=gate, fc=FC_KK3)
    return (msl if out is None else out), dict(zip(numbers, counts))


"#,
    );
    Ok(())
}
