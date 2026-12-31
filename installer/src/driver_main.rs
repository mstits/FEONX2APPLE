//! Feed the pre-pipeline planner facts in acquisition order. The pinned
//! driver retains its package objects, context stack and seed handoff.
use anyhow::{Context, Result, ensure};

const INPUT: &str = r#"    explicit_work = work_dir(args) if existing and aoc_dir is None else None
    source = main_plan('input', folder=str(nsp_dir), nup=bool(nup), dump=bool(dump),
                       existing=bool(existing), external=aoc_dir is not None,
                       work=str(explicit_work) if explicit_work is not None else None)
    if source == 'existing':
        args = types.SimpleNamespace(**vars(args))
        args.work_dir = str(nsp_dir)
        explicit_work = None
    else:
        explicit_work = work_dir(args)
"#;

const SCAN: &str = r#"    scanner = main_plan('scan', source=source, selected=bool(PROGRAM_INDEX),
                        available=bool(PROGRAM_INDEX and source == 'folder' and PROGRAM_INDEX in pack_dump.programs(nsp_dir)))
    in_progs = getattr(args, 'in_programs', None)
    packed_with = in_progs.get('program_of') if isinstance(in_progs, dict) else None
    if scanner == 'nup':
        app, fam = scan_nup(nup, wanted, explicit_program, packed_with)
    elif scanner == 'dump':
        app, fam = scan_dump(nsp_dir, wanted, requested, explicit_program, packed_with)
    else:
        app, fam = scan_existing_build(nsp_dir, wanted)
"#;

const OVERVIEW: &str = r#"    package = None
    if nup:
        pkg = fam['nup']
        package = dict(count=len(nup), name=str(pkg.name), application=pkg.application if pkg.siblings else 0,
                       multi=bool(getattr(pkg, 'multi_program', False)),
                       siblings=[(i, row[0]) for i, row in pkg.siblings.items()],
                       apart=list(getattr(pkg, 'apart', ())), programs=pack_nup.PROGRAMS,
                       no_base=pack_nup.NO_BASE if fam['base'] is None else None)
    for line in main_plan('overview', source=source, app=app, updates=len(fam['updates']),
                          dlc=len(fam['dlc']), package=package):
        say(line)
"#;

const PROFILE: &str = r#"    alias_opts, survey_opts = main_plan('lookup', forced=bool(force), registered=bool(g),
                                        root=str(root) if root else None, requested=requested or '')
    for opts in (alias_opts, survey_opts):
        if opts and 'home' in opts: opts['home'] = Path(opts['home'])
    alias = None if alias_opts is None else same_build(nsp_dir, app, fam, keys, repo, env, own, aliases=aliases, **alias_opts)
    if alias:
        g = alias[0]; say(f'no game profile for {app:016X}, but its main build {alias[2]} is game profile {g.id}\'s {alias[1]} ({g.get("name", "")}) under another title ID')
    if g is None:
        check_capstone(survey=True)
        pdir = profile_folder(args, nsp_dir, app)
        dest = pdir / f'{app:016X}'
        plan = main_plan('survey', app=app, source=source, only=bool(args.survey_only or SURVEY_ONLY),
                         cached=(dest / 'game.tsv').exists(), forced=bool(force), home=str(home), folder=str(nsp_dir))
        if plan['clear']: rmtree(derived_key(dest)); rmtree(derived_split_key(dest))
        if plan['reuse']: say(plan['reuse'])
        else:
            facts = survey(nsp_dir, app, fam, keys, repo, py, env, **survey_opts)
            if plan['report'] is None: return
            facts['survey'] = plan['report']
            write_profile(dest, app, facts, program_of=packed_with)
        games_dir_first(env, pdir)
        if plan['shadow'] and _feo_profiles(args, nsp_dir, app, provider=gamemod)[1]:
            os.environ['DM_GAMES_FIRST'] = env['DM_GAMES_FIRST'] = '1'; shadowed = True
        g, provisional = gamemod.load(dest.name), True
        say('[RED] provisional game profile: values guessed from the survey, the game may not boot; bring it up per docs/agents after packing')
"#;

const WORK: &str = r#"    parent_romfs = getattr(args, 'parent_romfs', None)
    paths, mount = main_plan('workspace', work=str(work), repo=str(repo), pack=mac_pack,
                             output=str(out_file) if out_file else None,
                             parent=str(parent_romfs) if parent_romfs is not None else None)
    xlate, tmp, logs, ex = map(Path, paths)
    say(f'Mac build folder (extracted files are kept): {work}')
    work_tmp = cleanup.enter_context(scratch_work(tmp, g.id, scratch_environ(tmp)))
    env.update(DM_GAME=g.id, DM_ROOT=str(work), WORK=str(work_tmp))
"#;

const MEASURE: &str = r#"    ex.mkdir(parents=True, exist_ok=True); tmp.mkdir(exist_ok=True)
    if mount is not None:
        programs_file = work_tmp / 'programs.tsv'
        programs_file.write_text(mount, encoding='utf-8')
        env['DM_PROGRAMS'] = str(programs_file)
    under, siblings = fam.get('under'), fam.get('sibling_romfs')
    def image(b, u):
        if nup: return pack_nup.romfs_bytes(fam['nup'], u or b, b)
        path = (u or b) / 'romfs'
        return pack_dump.layered_size(under, path) if under is not None else str(path)
    reader, romfs_sizes = main_plan('schedule', source=source, siblings=list(map(str, (siblings or {}).values())),
                                           images=[] if existing else [(v, image(b,u)) for v,(b,u) in picks.items()])
"#;

const EXTRACT: &str = r#"    dirs, dump_extra = {}, {}
    if under is not None: dump_extra['under'] = under
    if siblings: dump_extra['siblings'] = siblings
    for ver in versions:
        b, u = picks[ver]
        if reader == 'reuse':
            dirs[ver] = u or b
        elif reader == 'nup':
            dirs[ver] = extract_nup(ex, ver, u or b, b, app, fam['nup'], g.get('romfs_marker'), total=romfs_sizes[ver])
        else:
            dirs[ver] = extract_dump(ex, ver, u or b, app, total=romfs_sizes[ver], **dump_extra)
"#;

const FINISH: &str = r#"    dlc_roms = list(map(Path, main_plan('dlc', folder=str(aoc)))) if aoc else []
    upgrade_stub, keep_base_shaders = stage_upgrade_split(game, app, dlc_roms)
    finish = main_plan('finish', source=source, upgrade=upgrade_stub is not None, provisional=bool(provisional),
                       keep_base=bool(keep_base_shaders), child=in_progs is not None)
    game_romfs = rfs.source(game) if finish['game'] else upgrade_stub
    split_romfs = rfs.source(game) if finish['split'] else game_romfs
    if finish['reconcile']: g = reconcile_provisional_marker(g, game_romfs)
    base = dirs[base_version]
    edition = edition_control(work, app, fam, nsp_dir if finish['dump'] else None, g=g) if finish['edition'] else None
    app_name = extracted_app_name(args.app_name, APP_NAME, game, base, g.get('name'), edition)
"#;

// Image accounting shares the same no-follow walk used for workspace
// estimates. Polls are asynchronous, so only paths cross the boundary.
fn measurements(driver: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "def tree_size(d):",
            "def in_ipython(",
            r#"def tree_size(d):
    return tuple(_driver_plan('main', op='tree', root=str(d)))


"#,
        ),
        (
            "def romfs_progress(dst, siblings):",
            "def extract_nup(",
            r#"def romfs_progress(dst, siblings):
    parts = [dst / 'RomFS.img.part', *(dst / pack_nup.PROGRAMS / f'{i}.img.part' for i in sorted(siblings))]
    return lambda: _driver_plan('main', op='progress', parts=parts)


"#,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected measurement hook {start}"
        );
        let first = driver.find(start).context("Missing measurement hook")?;
        let last = first
            + driver[first..]
                .find(end)
                .context("Missing measurement boundary")?;
        driver.replace_range(first..last, body);
    }
    Ok(())
}

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    measurements(driver)?;
    let start = driver
        .find("def _main(args, cleanup):\n")
        .context("Missing build entry")?;
    let end = start
        + driver[start..]
            .find("    return _seed_hooks.call_pipeline(_run_build_pipeline, locals())\n")
            .context("Missing build handoff")?;
    let mut main = driver[start..end].to_owned();
    for (first, after, replacement) in [
        (
            "    if PROGRAM_INDEX < 0:",
            "    global ROMFS_FROM;",
            r#"    def main_plan(op, **facts): return _driver_plan('main', op=op, **facts)
    selected = main_plan('program', index=str(PROGRAM_INDEX), explicit=args.program is not None)
    explicit_program = PROGRAM_INDEX if selected else None
"#,
        ),
        (
            "    if mac and not apple_silicon():",
            "    check_native_python()",
            "    main_plan('host', platform=platform, silicon=bool(apple_silicon()))\n",
        ),
        (
            "    if aoc_dir is not None and not dump:",
            "    root, out_file, out_dir,",
            INPUT,
        ),
        (
            "    if PROGRAM_INDEX and (existing",
            "    try:\n        _driver_plan('selected'",
            SCAN,
        ),
        ("    if nup:\n        say(f'", "    force =", OVERVIEW),
        (
            "    alias = None if force or g",
            "    say(f'game profile: ",
            PROFILE,
        ),
        (
            "    if mac_pack and out_file and out_file.suffix",
            "    check_prereqs(env, xlate, mac)",
            WORK,
        ),
        (
            "    ex = work / 'extract';",
            "    short, check_heap, steps =",
            MEASURE,
        ),
        ("    dirs = {}\n", "    check_formats(dirs)", EXTRACT),
        (
            "    if graphics not in ",
            "    play = getattr(args,",
            r#"    captured_gl = main_plan('sources', id=g.id, graphics=graphics, gl=bool(gl_want), vk=bool(vk_want))
    src = build_sources(repo, game, g.modules_in(game / 'ExeFS'), captured_gl=captured_gl, graphics=graphics)
"#,
        ),
        ("    dlc_roms = sorted(", "", FINISH),
    ] {
        let mut hits = main.match_indices(first);
        let (i, _) = hits
            .next()
            .with_context(|| format!("Missing main hook {first}"))?;
        ensure!(hits.next().is_none(), "Ambiguous main hook {first}");
        let j = if after.is_empty() {
            main.len()
        } else {
            i + main[i..]
                .find(after)
                .with_context(|| format!("Missing main boundary {after}"))?
        };
        main.replace_range(i..j, replacement);
    }
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_main.rs"));
    driver.replace_range(start..end, &format!("# feo preparation {stamp}\n{main}"));
    Ok(())
}
