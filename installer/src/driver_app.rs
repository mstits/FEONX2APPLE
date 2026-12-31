//! Bind the driver's live profile, prebuild worker and progress callbacks to
//! in-process Rust plans. Keep the Mac functions callable by seed builds.
use anyhow::{Context, Result, ensure};

const RUN: &str = r#"def _env_text(path):
    try: return Path(os.path.expanduser(path)).read_text(errors='replace')
    except OSError as e: raise BuildError(f'cannot read the environment file (--env-file / DM_ENV_FILE): {e}') from e


def env_file_pairs(path):
    return dict(_driver_plan('mac', op='environment', text=_env_text(path)))


def build_env_file(work, env_file, motion):
    if motion: return env_file
    path, data = _driver_plan('mac', op='environment', work=work, text=_env_text(env_file) if env_file else '')
    Path(path).write_text(data)
    return path


def mac_host(py, repo, work, env, logs, g):
    PROG.stage('Mac host', step='building')
    plan = _driver_plan('mac', op='host', python=py, repo=repo, work=work, logs=logs, source=os.environ.get('STD_FONT') or None)
    host = build_mac_host(repo, Path(plan['host']), env, logs, g)
    PROG.set(step='shared fonts')
    font, stamp, src = (Path(plan[k]) for k in ('font','stamp','source'))
    st = src.stat() if src.is_file() else None
    key = fingerprint(('files', list(map(Path, plan['files']))), ('font', str(src), st and st.st_size, st and int(st.st_mtime)))
    if not Path(plan['check']).is_file() or reused(stamp, key) is None:
        rmtree(stamp); rmtree(font); font.mkdir(parents=True, exist_ok=True)
        run(plan['command'], Path(plan['log']), env=env)
        stamp.write_text(f'{key}\n')
    PROG.end(str(host))
    return host, font


def mac_run(work, game, patched, host, font, msl, aoc, gfx, lang, env, logs, g, env_file='', partial=False, parts=None, jit=False, nvn_runtime=None, romfs=None, program_index=None, romfs_overlay=''):
    paths = _driver_plan('mac', op='run_paths', work=work, game=game, partial=bool(partial), jit=bool(jit))
    for d in paths['dirs']: Path(d).mkdir(parents=True, exist_ok=True)
    if paths['clear']: Path(paths['clear']).unlink(missing_ok=True)
    play = None
    if paths['capture']:
        play = prepare_jit_capture(Path(paths['capture']), patched, g) / 'play'
        play.mkdir(parents=True, exist_ok=True)
    text = _env_text(env_file) if env_file else ''
    selected = PROGRAM_INDEX if program_index is None and PROGRAM_INDEX and g.get('program_of', '') else None
    with (_library_stage() if gfx == 'nvn' else contextlib.nullcontext()) as ask:
        pre = ask('prebuild', work=work, pairs=g.table('shader_pairs.tsv'), supplemental=g.table('pso_pairs.tsv'),
                  zero=g.get('depth_mode', 'gl') == 'zero') if ask else None
        plan = _driver_plan('mac', op='launch', work=work, game=game, patched=patched, host=host, font=font,
                            msl=msl, aoc=aoc or None, lang=lang, shader_map=g.table('shader_map.tsv') if ask else None,
                            obsolete=OBSOLETE, runtime=nvn_runtime or None, partial=bool(partial), play=play, selected=selected,
                            program=program_index, text=text, overlay=romfs_overlay or '', prebuild=pre,
                            romfs=romfs or None, logs=logs)
        if pre:
            PROG.add(1); PROG.stage('Pipeline prebuild', step='building')
            penv = run_saves.cloud_off({**env, **plan['prebuild']})
            def prebuild_line(line):
                if report := ask('prebuild_line', line=line): PROG.set(**report)
            run([host], Path(plan['log']), env=penv, cwd=Path(plan['cwd']), on_line=prebuild_line)
            PROG.end()
    if parts is not None:
        renv = {k:Path(v) if path else v for k,v,path in plan['env']}
        parts.update(env=renv, host=host, arg=patched, cwd=Path(plan['cwd']))
    return plan['command']


"#;

const APP: &str = r#"def mac_shader_library(repo, msl, gfx):
    folder = _driver_plan('mac', op='library', gfx=gfx, msl=msl, chain=chain_of(repo) if gfx == 'nvn' else None)
    return Path(folder) if folder else ''


def mac_app(py, repo, out, app, work, game, patched, host, font, msl, aoc, gfx, lang, g, name, version, bundle_id, icon, sign, env, logs, env_file='', gpus='', programs=None, control=None, prebake=False, romfs=None, romfs_overlay='', package='', romfs_dir=None):
    lib = mac_shader_library(repo, msl, gfx)
    programs = programs or {}
    cfg = _driver_plan('mac', op='settings', work=work, repo=repo, game=game, host=host, patched=patched, logs=logs,
                       profile=g.dir, control=control or None, gfx=gfx, lang=lang, prebake=bool(prebake),
                       programs=[(r.get('gfx',''), r['patched']) for r in programs.values()],
                       pairs=g.table('shader_pairs.tsv') if gfx == 'nvn' else None)
    pso = None
    if cfg['archive']:
        pso = mac_pso(py, repo, work, lib, g, gpus, env, logs, host=host if cfg['warm'] else None)
    PROG.stage('Mac app', step='starting')
    Path(cfg['settings']).parent.mkdir(parents=True, exist_ok=True)
    run(cfg['command'], Path(cfg['log']), env={**env, **cfg['env']})
    children = [(n,{k:r[k] for k in ('patched','romfs','msl','tables','html')}) for n,r in programs.items()]
    plan = _driver_plan('mac', op='bundle', repo=repo, out=out, app=app, work=work, game=game, patched=patched,
                        host=host, font=font, lib=lib, aoc=aoc, lang=lang, tables=g.table('shader_map.tsv'), name=name,
                        version=version, bundle_id=bundle_id, icon=icon, sign=sign, logs=logs,
                        env_file=Path(os.path.expanduser(env_file)).resolve() if env_file else None,
                        programs=children, control=cfg['control'], settings=cfg['settings'], romfs=romfs or None,
                        overlay=romfs_overlay or '', package=package, romfs_dir=romfs_dir or None, category=g.get('app_category'),
                        marker=g.get('romfs_marker'), pso=pso, supplemental=g.table('pso_pairs.tsv') if gfx == 'nvn' else None)
    unchanged = False
    def line(ln):
        nonlocal unchanged
        if ln.startswith('step: '): PROG.set(step=ln[6:].strip())
        if ln.startswith('app: ') and ln.endswith(', reused (inputs unchanged)'): unchanged = True
    run(plan['command'], Path(plan['log']), env=env, on_line=line)
    if not Path(plan['check']).is_file(): raise BuildError(f'no app at {out}')
    PROG.end(f'{out.name}, ' + ('reused (inputs unchanged)' if unchanged else amount(tree_size(out)[1], 'B')))


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (first, next, replacement) in [
        ("def env_file_pairs(", "def games_dir_first(", RUN),
        ("def mac_shader_library(", "def last_build_path(", APP),
    ] {
        ensure!(
            driver.matches(first).count() == 1 && driver.matches(next).count() == 1,
            "Unexpected Mac driver boundaries {first} to {next}"
        );
        let start = driver.find(first).context("Missing Mac driver stage")?;
        let end = driver[start..]
            .find(next)
            .context("Missing Mac driver boundary")?
            + start;
        driver.replace_range(start..end, replacement);
    }
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_app.rs"));
    driver.push_str(&format!("\n# feo Mac app and launch {stamp}\n"));
    Ok(())
}
