//! Prune only after a successful full build. The packer keeps the previous
//! libraries in the driver's normal per-build recovery folder.
use anyhow::{Context, Result, ensure};
pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let begin = driver
        .find("def prune_stale_chains(")
        .context("Missing shader library cleanup")?;
    let end = begin
        + driver[begin..]
            .find("def shader_profile_key(")
            .context("Missing shader cache boundary")?;
    driver.replace_range(begin..end,r#"def _prune_mac_shaders(mode, sh, chain):
    try:
        report = json.loads(_feo_pack('shader-cache', mode, sh, chain, BUILD_STARTED or obsolete_stamp()))
    except (BuildError, OSError, ValueError, TypeError) as e:
        say(f'[RED] could not clean the shader cache {sh}: {e}')
        return [], 0
    for message in report['warnings']: say(f'[RED] {message}')
    names, size = report['libraries'], report['library_bytes']
    if names: say(f'removed old shader libraries {", ".join(names)} ({amount(size, "B")}) to {OBSOLETE}/')
    for n, target, source in report['kept']:
        say(f'kept {n:,} {target} Metal compiles of {source}: this build compiled none for {target}')
    old, total = report['generations'], report['generation_bytes']
    if old: say(f'removed old shader compile caches {", ".join(old)} ({total / 1e9:.2f} GB) to {OBSOLETE}/')
    n, size = report['removed'], report['shader_bytes']
    if n: say(f'removed old shader cache entries: {n:,} ({amount(size, "B")})')
    return names, n


def prune_stale_chains(sh, chain):
    return _prune_mac_shaders('libraries', sh, chain)[0]


def prune_shader_cache(sh, chain):
    return _prune_mac_shaders('entries', sh, chain)[1]


"#);
    let begin = driver
        .find("def retire(")
        .context("Missing obsolete generation staging")?;
    let end = begin
        + driver[begin..]
            .find("def rmtree(")
            .context("Missing cleanup boundary")?;
    ensure!(
        !driver[end..].contains("retire("),
        "Unexpected obsolete generation writer"
    );
    driver.replace_range(begin..end, r#"def empty_obsolete(work):
    root = work / OBSOLETE
    if not BUILD_STARTED or not root.is_dir(): return
    try: size = int(_feo_pack('obsolete', work, BUILD_STARTED))
    except (BuildError, ValueError, OSError) as e:
        say(f'[RED] could not clean {root}: {e}')
        return
    if size: say(f'no longer used: {amount(size, "B")} in {root}, removed after the next successful build (deleting the folder now costs nothing)')


"#);
    Ok(())
}
