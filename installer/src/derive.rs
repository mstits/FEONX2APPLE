//! Pass imported module names and literal patch-table keys to the packer.
//! The survey and Python AST readers stay in the driver. The packer owns the
//! resulting profile, both cache keys and the generated table lifetimes.
use anyhow::{Context, Result};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def derive_profile(")
        .context("Missing profile derivation")?;
    let end = start
        + driver[start..]
            .find("\n# ---- Stage reuse:")
            .context("Missing derivation boundary")?;
    driver.replace_range(start..end,r#"def derive_profile(g, pdir, ver, d, mods, app=None, shader_only=False, *, nup_label=''):
    exefs, patches = d / 'ExeFS', g.dir / 'patches.py'
    add = pg.main_modules(exefs, mods) if not shader_only and (exefs / 'main').is_file() else {}
    request = dict(profile=str(g.dir), target=str(pdir), extract=str(d), games=str(gamemod.HERE),
                   id=g.id, title=g.title_id, app=app, version=ver, label=nup_label, shader_only=shader_only,
                   modules=list(mods), imports=list(add.items()),
                   builds=[(b.get('main') or '', b.get('display') or '') for b in g.builds().values()],
                   steps=[v if isinstance(v, str) else '' for v in frame_step_builds(patches)],
                   matched='main' in frame_step_builds(patches, 'MATCH_FRAME_STEP'))
    try:
        proc = subprocess.run([_FEO_PACK, 'derive'], input=json.dumps(request), capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if proc.returncode: raise BuildError(proc.stderr.strip().removeprefix('Error: ') or 'Profile derivation failed')
    notes, _, result = proc.stdout.rstrip('\n').rpartition('\n')
    for line in notes.splitlines(): say(line)
    return json.loads(result)


"#);
    Ok(())
}
