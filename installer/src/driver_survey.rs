//! The survey consumes live NUP and profile objects. Keep the existing
//! architecture checker and streaming report writer as the final consumers.
use anyhow::{Context, Result, ensure};

const PACKAGE: &str = r#"def _survey_plan(op, **facts):
    return _driver_plan('survey', op=op, **facts)


def package_size(fam, k):
    if fam.get('nup'): return k.name, k.nup.tree_bytes(k.root)
    return k.name, _survey_plan('package', path=k, dump=bool(fam.get('dump')), existing=bool(fam.get('extracted')))


"#;

const SURVEY: &str = r#"def check_versions_aarch64(dirs, logs, g, name):
    arch = getattr(g, 'get', lambda *_: '')('arch', '') if dirs else ''
    versions = _survey_plan('versions', dirs=list((dirs or {}).items()), arch=arch)
    if versions is None: return
    error = _feo_build_inputs('check', dict(versions=versions, logs=str(logs), profile=g.id, name=name,
                              registered=[(v, b.get('display') or '') for v, b in g.builds().items()]))
    if error: raise Arm32Error(error)


def survey(nsp_dir, app, fam, keys, repo, py, env, home=None, requested=None):
    have = nsp_versions(fam)
    version = input_version(have, requested)
    upd, base, nup = have[version], fam['base'], fam.get('nup')
    source = upd or base
    plan = _survey_plan('start', app=app, folder=nsp_dir, home=home, nup=bool(nup), existing=bool(fam.get('extracted')))
    work, tmp, ex, code, control, nro_dir = map(Path, plan['paths'])
    say(plan['intro'])
    PROG.plan(3)
    rmtree(tmp)
    PROG.stage('survey: RomFS manifest')
    say(plan['manifest'])
    if plan['reader'] == 'nup': n = survey_nup(nup, source, base, tmp)
    elif plan['reader'] == 'existing': n = survey_extracted(source, tmp)
    else: n = survey_dump(source, tmp, under=fam.get('under'), siblings=fam.get('sibling_romfs'))
    say(f'  {n:,} RomFS files listed')
    swap_in(tmp, ex)
    PROG.stage('survey: code modules', step='reading')
    dv = nacp.display_version(control)
    if not dv and nup: dv = pack_nup.display_label(source)
    title, label, display, what = _survey_plan('labels', app=app, name=nacp.name(control) or '',
        fallback=nsp_dir.name if fam.get('dump') else '', display=dv or '')
    check_aarch64(code, what)
    F = pg.facts_of(code, ex / 'romfs_manifest.tsv')
    mods, rom = F['mods'], F['romfs']
    script, census, imports = _survey_plan('tools', repo=repo, work=work, modules=list(mods))
    for progress, module, log in census:
        PROG.set(**progress)
        run([py, Path(script), Path(module)], Path(log), env=env)
    PROG.stage('survey: imports vs host hooks')
    symbols, host, log = map(Path, imports)
    run([py, symbols, host, '-', code], log, env=env)
    PROG.end()
    G = pg.guess(F)
    keep, paths = _survey_plan('modules', root=nro_dir, keep=G['modules'][0])
    nros = {p.name: p for p in map(Path, paths)}
    added = pg.nro_modules(code, nros, keep) if nros else {}
    def counts(key, sizes, limit=None):
        return [(k, n, rom[sizes][k]) for k, n in rom[key].most_common(limit)]
    # Preserve package identity and the engine's load order across the bridge.
    base_size = package_size(fam, base) if base is not None else None
    exts = rom['exts']
    signals, request = _survey_plan('report', code=code, version=version, sysres=F['sysres'],
        updates=[(str(v), package_size(fam, p), p is upd) for v, p in fam['updates']],
        magics=counts('mags', 'magb'), pak=exts['.pak'], gl_files=[exts.get(e, 0) for e in pg.GL_FILES],
        unreal='Unreal' in F.get('main_markers', ()),
        candidates=[(m, 'glslcCompile' in mods[m]['exports']) for m in sorted({*keep, *added}, key=pg.load_order)])
    imports = mods['main']['imports']
    shaders = pg.shader_sources(imports, F['glsl_src'], **signals, gl_names=F.get('gl_names', 0),
        gl_src=F.get('gl_src', 0), nro_imports=frozenset(pg.romfs_nro_imports(nro_dir)),
        gl_fixed_calls=F.get('gl_fixed_calls', False), vk_named=F.get('named_vulkan', False), dxlib_glsl=F.get('dxlib_glsl', 0))
    request.update(app=app, title=label, display=display, base=base_size, base_selected=upd is None,
        dlc=[package_size(fam, p) for _, _, p in fam['dlc']],
        modules=[(n, m['kind'], m['bid'], m['sizes'], m['bss']) for n, m in mods.items()],
        program=F['program'], sdk=list(F['sdkver']), components=list(F['comps']), unity=list(F['unity']),
        read=pg.UNITY_READ, markers=list(F['markers'].items()), glslc=F['glslc'], nvn='nvnBootstrapLoader' in imports,
        files=rom['n'], size=rom['bytes'], top=counts('tops', 'topb', 20), extensions=exts.most_common(20),
        nro=exts['.nro'], nrr=exts['.nrr'], rules=_header_rules(pg.MAGICS, 15), shaders=shaders,
        added=list(added), profile=list(G.items()))
"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_survey.rs"));
    let package = format!("# feo survey {stamp}\n{PACKAGE}");
    for (start, stop, body) in [
        (
            "def package_size(fam, k):",
            "MANIFEST_HEAD = ",
            package.as_str(),
        ),
        (
            "def check_versions_aarch64(dirs, logs, g, name):",
            "    try:\n        result = subprocess.run([_FEO_PACK, 'build-plan', 'survey', work]",
            SURVEY,
        ),
        (
            "    say(f'survey report:",
            "\n\n\n# ---- Provisional profile (a game with no profile in dm/games) ----",
            "    say(plan['report'])\n    return {'F': F, 'name': title, 'display': display, 'version': version}",
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1 && driver.matches(stop).count() == 1,
            "Unexpected survey hook {start}"
        );
        let from = driver.find(start).context("Missing survey hook")?;
        let to = from
            + driver[from..]
                .find(stop)
                .context("Missing survey boundary")?;
        driver.replace_range(from..to, body);
    }
    Ok(())
}
