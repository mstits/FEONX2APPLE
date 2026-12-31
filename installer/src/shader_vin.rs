//! Expose the Rust shadow-input translator through the pinned builder's API.
use anyhow::{Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    ensure!(
        script.matches("def variant(msl):").count() == 1,
        "Missing vertex input variant hook"
    );
    let start = script
        .find("import re\n")
        .ok_or_else(|| anyhow::anyhow!("Missing vertex input imports"))?;
    script.replace_range(
        start..,
        r#"SLOT0, SLOT_END = 16, 31


def variant(msl):
    source, result = _feo_shader('vin', 'variant', msl=msl)
    return source, result if source is None else [dict(row) for row in result]
"#,
    );
    Ok(())
}
