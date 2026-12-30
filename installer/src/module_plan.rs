//! Plan module metadata in Rust. Keep the survey's import reader and
//! archive extraction in the pinned tools, and use the driver's transaction
//! helpers to publish the resulting profile and module directory.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (first, next, body) in [
        (
            "def patch_files(",
            "\ndef resolve_exefs_patches(",
            r#"def _module_plan(mode, *args, data=None):
    try:
        result = subprocess.run([_FEO_PACK, 'module-plan', mode, *args],
                                input=json.dumps(data) if data is not None else None,
                                capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if result.returncode: raise BuildError(result.stderr.strip().removeprefix('Error: ') or 'Module planning failed')
    try: return json.loads(result.stdout)
    except ValueError as e: raise BuildError('Invalid module plan') from e


def patch_files(repo, exe_dir, mods, game_id=None):
    inputs = [list(mods), str(game_id) if game_id else None, list(map(str, gamemod.extra_dirs()))]
    return list(map(Path, _module_plan('patches', repo, exe_dir, data=inputs)))


def _nrr_files(romfs, *extra):
    return list(map(rfs.Path, _module_plan('inventory', romfs, *extra)))

"#,
        ),
        (
            "def collect_nros(",
            "\ndef ensure_arm32_xlate(",
            r#"def collect_nros(py, repo, romfs, dst, env, logs, dlc_roms=()):
    def manifest(policy, *key):
        names = _module_plan('manifest', dst, policy, *key)
        return None if names is None else {name: dst / (name + '.nro') for name in names}

    if not romfs.exists(): return manifest('seed')
    nrrs = _nrr_files(romfs, *dlc_roms)
    kf = dst.with_name(dst.name + '.key')
    if not nrrs:
        rmtree(dst); rmtree(kf)
        return {}
    key = fingerprint(('files', nrrs + [repo / f for f in ('dm/tools/nro_collect.py', 'dm/tools/decomp.py', 'dm/tools/nso_syms.py', 'dm/gfx/tools/smash_arc.py', 'dm/tools/romfs.py',
                                                           'dm/tools/hovercraft.py')]), ('tree', romfs), *dlc_inputs(dlc_roms))
    cached = manifest('cached', key)
    if cached is not None: return cached
    tmp = dst.with_name(dst.name + '.partial'); rmtree(tmp)
    PROG.set(step=f'finding the NROs {len(nrrs)} NRR files register')
    cmd = [py, repo / 'dm/tools/nro_collect.py', romfs, tmp, '--missing-ok']
    for d in dlc_roms: cmd += ['--extra', d]
    run(cmd, logs / 'nro_collect.log', env=env)
    names = _module_plan('manifest', tmp, 'fresh')
    rmtree(kf); swap_in(tmp, dst); kf.write_text(f'{key}\n')
    return {name: dst / (name + '.nro') for name in names}


def provisional_modules(g, exe_dir, nros):
    modules = g.words('modules')
    add = pg.nro_modules(exe_dir, nros, modules) if nros else {}
    changes = {}
    def row(lines):
        rows, edits, messages = _module_plan('provisional', exe_dir, data=[modules, list(add.items()), lines])
        changes.update(edits)
        for message in messages: say(message)
        return rows
    return set_keys(g, changes, 'After the NRO collection', edit=row)

"#,
        ),
    ] {
        ensure!(
            driver.matches(first).count() == 1,
            "Unexpected driver boundary {first}"
        );
        let start = driver.find(first).context("Missing module helper")?;
        let end = start
            + driver[start..]
                .find(next)
                .context("Missing module boundary")?;
        driver.replace_range(start..end, body);
    }
    Ok(())
}
