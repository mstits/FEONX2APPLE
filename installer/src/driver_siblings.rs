//! Keep recursive calls, live package identities and publication in the
//! driver. All sibling requests use the installed build planner.
use anyhow::{Context, Result, ensure};

const ROOTS: &str = r#"def _sibling_plan(op, **facts):
    return _driver_plan('siblings', op=op, **facts)


def _profile_roots(env, dirs, prepend):
    process, local = _sibling_plan('roots', prepend=prepend, process=gamemod.extra_dirs(),
                                   local=gamemod.extra_dirs(env), dirs=[p or None for p in dirs], first=os.environ.get('DM_GAMES_FIRST'))
    os.environ.update(process)
    env.update(local)


def games_dir_first(env, pdir):
    _profile_roots(env, [pdir], True)


def merge_games_dir(env, dirs):
    _profile_roots(env, dirs, False)


"#;

const CHILDREN: &str = r#"def _sibling_present(idx, pid, fam, nsp_dir):
    source = fam or {}
    nup = source.get('nup')
    row = nup.siblings.get(idx) if nup is not None else None
    # The dump index already includes the program ID. Reopening each NPDM
    # separately would repeat both parsing and process startup.
    return _sibling_plan('present', index=idx, pid=pid, known=fam is not None,
                         nup=row[0] if row is not None else None,
                         dump=pack_dump._dump('programs', nsp_dir) if nup is None and source.get('dump') and nsp_dir is not None else None)


def other_programs(args, g, first=None, *, provisional=False, discovered=None, app=None, base_version=0, parent_romfs=None, fam=None, nsp_dir=None):
    global PROGRAM_INDEX
    if getattr(args, 'in_programs', None) is not None: return {}
    declared = g.get('programs', '')
    if not declared and not (provisional and discovered): return {}
    base = g.title_id if app is None else app
    inputs = [(n, bool(info and info.get('in_base')), bool(info and info.get('in_update')))
              for n, info in discovered.items()] if not declared else []
    targets = _mac_manifest('targets', declared=declared, base=base, discovered=inputs)
    parent, jobs = _sibling_plan('children', parent=base, automatic=not declared, base_version=str(base_version),
                                 profile_root=g.dir.parent if provisional else None,
                                 targets=[(n, only, pid is None or _sibling_present(n, pid, fam, nsp_dir)) for n, pid, only in targets])
    runs, saved = {}, PROGRAM_INDEX
    try:
        for message, fields, skip in jobs:
            say(message)
            sub = types.SimpleNamespace(**vars(args))
            vars(sub).update(fields, in_programs=dict(first or {}, program_of=parent), parent_romfs=parent_romfs)
            try: runs[fields['program']] = main(sub)
            except Arm32Error as e:
                if skip is None: raise
                say(f'{skip} ({e})')
    finally:
        PROGRAM_INDEX = saved
    return runs


"#;

const EDITION: &str = r#"def edition_control(work, app, fam, dump_dir=None, g=None):
    n = (fam or {}).get('nup')
    plan = _sibling_plan('edition', app=app, work=work, nup=n is not None, dump=dump_dir is not None)
    if plan is None: return None
    programs = list(profile_programs(g if g is not None else app))
    if not programs: return None
    source, create, out = plan
    if source == 'nup':
        idx = _feo_meta('edition', programs=programs, siblings=[(i, row[0]) for i, row in n.siblings.items()])
        if idx is None: return None
        selected, sibling = pack_nup.sibling_package(n, idx)
        choice = _sibling_plan('packages', selected=selected in n.packages,
                               sibling=None if sibling is None else sibling in n.packages)
        if choice is None: return None
        application = pack_nup.app_package(n)
        fallback = sibling
        if choice == 'inspect':
            hint = getattr(application, '_feo_base_empty', None)
            size = application.nup.tree_bytes(application.root) if hint is None else None
            if _sibling_plan('fallback', empty=hint, bytes=size): fallback = application
        Path(create).mkdir(parents=True, exist_ok=True)
        pack_nup.control(selected, Path(out), fallback, application, say=lambda s: None)
    else:
        Path(create).mkdir(parents=True, exist_ok=True)
        if not _feo_meta('edition', programs=programs, dump=dump_dir, work=work): return None
    return Path(out) if (Path(out) / 'control.nacp').is_file() else None


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_siblings.rs"));
    let roots = format!("# feo sibling programs {stamp}\n{ROOTS}");
    ensure!(
        !driver.contains("def _sibling_plan("),
        "Duplicate sibling planner"
    );
    for (start, end, body) in [
        (
            "def games_dir_first(",
            "def finalize_provisional_programs(",
            roots.as_str(),
        ),
        ("def _sibling_present(", "def write_mac_programs(", CHILDREN),
        ("def edition_control(", "def mac_shader_library(", EDITION),
    ] {
        ensure!(
            driver.matches(start).count() == 1 && driver.matches(end).count() == 1,
            "Unexpected sibling planner hook {start}"
        );
        let first = driver.find(start).context("Missing sibling planner hook")?;
        let last = first
            + driver[first..]
                .find(end)
                .context("Missing sibling planner boundary")?;
        driver.replace_range(first..last, body);
    }
    Ok(())
}
