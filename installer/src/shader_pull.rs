//! Keep the decoder and line helpers shared with dmsh_side. The Rust pass
//! returns their insertion point as two fragments so neither constant needs
//! to travel through JSON for every vertex shader.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let (header, logic) = script
        .split_once("def _params(rest):")
        .context("Missing vertex pulling header")?;
    let decoder = logic
        .split_once("FETCH = ")
        .and_then(|(_, s)| s.split_once("\ndef _drop_entries(msl, keep):"))
        .context("Missing vertex pulling decoder")?
        .0;
    ensure!(
        header.contains("\nSLOT = 16 ")
            && header.contains("\nWL_LINE = 15 ")
            && header.contains("\nWL_MSL = ")
            && decoder.contains("'dmsh_pull.metal'")
            && logic.contains("\ndef variant(msl)"),
        "Unexpected vertex pulling ABI"
    );
    let mut result = header.replace("import os, re\n", "import os\n");
    result.push_str("FETCH = ");
    result.push_str(decoder);
    result.push_str(
        r#"_HELPERS = (FETCH, FETCH + WL_MSL)


def _drop_entries(msl, keep):
    return _feo_shader('pull', 'drop_entries', msl=msl, keep=list(keep))


def variant(msl):
    parts, info = _feo_shader('pull', 'variant', msl=msl)
    if parts is None: return None, info
    before, wide, after = parts
    return ''.join((before, _HELPERS[wide], after)), dict(info)
"#,
    );
    *script = result;
    Ok(())
}
