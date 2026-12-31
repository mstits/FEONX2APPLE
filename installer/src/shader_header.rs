//! Use the Ryujinx header decoder for the Mac shader job and its reflection.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def early_fragment_tests(ctl, code):")
        .context("Missing fragment header pass")?;
    let stop = script[start..]
        .find("def unity_acescc_lut(")
        .context("Missing fragment header boundary")?;
    script.replace_range(
        start..start + stop,
        r#"def early_fragment_tests(ctl, code):
    return bool(_feo_shader.pixel(code, ctl) & 1)


def early_flag(ctl, code):
    return bool(_feo_shader.pixel(code, ctl) & 3)


def kills_pixels(code):
    return bool(_feo_shader.pixel(code) & 4)


def early_killer(ctl, code):
    return bool(_feo_shader.pixel(code, ctl) & 2)


def ps_omap(code):
    flags = _feo_shader.pixel(code)
    return flags >> 32 if flags & 8 else None


"#,
    );
    let start = script
        .find("    if stage == 'ps' and early_fragment_tests(")
        .context("Missing pixel job flags")?;
    let stop = script[start..]
        .find("    if stage in ('hs', 'ds')")
        .context("Missing pixel job boundary")?;
    script.replace_range(
        start..start + stop,
        r#"    if stage == 'ps':
        flags = _feo_shader.pixel(code, rec[ci:])
        if flags & 1: extra['early_fragment_tests'] = True
        elif flags & 2: extra['early_killer'] = True
"#,
    );
    for (src, dst) in [
        (
            "dmsh_meshstage.pixel_reads(code[",
            "_feo_shader.reads(code[",
        ),
        (
            "dmsh_ampere.sph_local_memory(code)",
            "_feo_shader.local(code)",
        ),
        (
            "ps_omap(open(j['code'], 'rb').read())",
            "ps_omap(open(j['code'], 'rb').read(0x50))",
        ),
    ] {
        ensure!(
            script.matches(src).count() == 1,
            "Unexpected SPH hook {src}"
        );
        *script = script.replacen(src, dst, 1);
    }
    Ok(())
}
