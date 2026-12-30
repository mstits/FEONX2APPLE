//! Keep the archive identity API shared by the offline builder and its batch workers.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let begin = driver
        .find("def archive_key(")
        .context("Missing archive identity function")?;
    let end = begin
        + driver[begin..]
            .find("def sdk(")
            .context("Missing archive identity boundary")?;
    driver.replace_range(
        begin..end,
        r#"def _feo_archive_keys(configuration, libraries, archs, platform, osmin, toolchain):
    archs = list(archs)
    if not archs: return {}
    # Send the standard color template once. Preserve every descriptor and
    # fall back to the original wire format for overrides or new layouts.
    template = None
    pd = configuration.get('pipeline_descriptors')
    rows = pd.get('render_pipeline_descriptors') if isinstance(pd, dict) else None
    if rows:
        expected = [dict.fromkeys(COLOUR, 'Unspecialized')] * 8
        if all(isinstance(r, dict) and r.get('color_attachments') == expected for r in rows):
            template = expected
            compact = [dict(r) for r in rows]
            for row in compact: del row['color_attachments']
            configuration = dict(configuration, pipeline_descriptors=dict(pd, render_pipeline_descriptors=compact))
    return _feo_pso('pso-identity', dict(configuration=configuration, libraries=libraries, template=template,
                    archs=archs, platform=platform, os_min=osmin, toolchain=toolchain))


def archive_key(configuration, libraries, arch, platform, osmin, toolchain):
    return _feo_archive_keys(configuration, libraries, [arch], platform, osmin, toolchain)[arch]


"#,
    );
    let old = "keys = {arch: archive_key(configuration, libraries, arch, a.platform, osmin, tv) for arch in archs}";
    ensure!(
        driver.matches(old).count() == 1,
        "Missing archive identity call"
    );
    *driver = driver.replacen(
        old,
        "keys = _feo_archive_keys(configuration, libraries, archs, a.platform, osmin, tv)",
        1,
    );
    Ok(())
}
