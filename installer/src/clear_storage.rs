//! Existing Mac builds already have indexed images. Survey them in place.
use anyhow::{Context, Result};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def survey_extracted(src, out):")
        .context("Missing existing build survey")?;
    let end = driver[start..]
        .find("# Resolve the installed Rust executable once.")
        .context("Missing survey command adapter")?;
    driver.replace_range(
        start..start + end,
        r#"def survey_extracted(src, out):
    count = _feo_pack('clear-storage', src, out)
    if not count.isdecimal(): raise BuildError('Invalid existing build survey result')
    return int(count)


"#,
    );
    Ok(())
}
