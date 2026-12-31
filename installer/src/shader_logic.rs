//! Keep the pinned MSL helper and the shader ABI imported by its callers.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def refused(msl):")
        .context("Missing fragment logic hook")?;
    ensure!(
        script[..start].contains("HELPER = ") && script[start..].contains("def entry(msl, e):"),
        "Incomplete fragment logic module"
    );
    script.truncate(start);
    script.push_str(
        r#"def refused(msl):
    return _feo_shader('logic', 'refused', msl=msl, buffer=dmsh_abi.LOGIC_BUFFER)


def constants(targets):
    return _feo_shader('logic', 'constants', targets=list(targets), first=dmsh_abi.LOGIC_FC)


def parts(members, var, gate=None):
    result = _feo_shader('logic', 'parts', members=members, var=var, gate=gate)
    if result is not None:
        consts, fetch, apply, targets = result
        return consts, fetch, apply, set(targets)


def entry(msl, e):
    result = _feo_shader('logic', 'entry', msl=msl, entry=e, buffer=dmsh_abi.LOGIC_BUFFER)
    if result is not None:
        return result[0], set(result[1])
"#,
    );
    Ok(())
}
