//! Keep scanner ownership and the live profile provider in Python. Program
//! choices, title checks, version ordering and diagnostics run in the module.
use anyhow::{Context, Result, ensure};

const VERSIONS: &str = r#"def _selection(op, **facts):
    return _driver_plan('selection', op=op, **facts)


def nsp_versions(fam):
    updates = list(fam['updates'])
    rows = _selection('versions', base=str(fam.get('base_version', 0)) if fam['base'] is not None else None,
                      updates=[str(v) for v, _ in updates])
    return {v: None if i is None else updates[i][1] for v, i in rows}


"#;

const PICKS: &str = r#"def pick_nsps(fam, have, versions):
    base, extracted = fam['base'], bool(fam.get('extracted'))
    versions = list(versions)
    def label(p): return (str(p) if extracted else p.name) if p else None
    names = {v: label(have[v]) for v in versions if v in have}
    notes, error = _selection('picks', base=base.name if base is not None else None, extracted=extracted,
                              base_version=str(fam['base_version']) if fam.get('base_version') else None,
                              have=names, versions=versions)
    for note in notes: say(note)
    if error: raise BuildError(error)
    return {v: (base, have[v]) for v in versions}


"#;

const NUP: &str = r#"def scan_nup(paths, want=None, program=None, packed_with=None):
    n = None
    try:
        n = pack_nup.Game(*paths)
        def siblings(): return [(i, row[0]) for i, row in n.siblings.items()]
        app, base, vers, dlc = pack_nup.scan(n, program)
        index, own = _feo_program_lookup('nup', app, siblings=siblings(),
                                         follow=program is None and want != app, packed_with=packed_with)
        if index is not None: app, base, vers, dlc = pack_nup.scan(n, index)
        apart, updates, addons, error = _selection('nup', app=app, application=n.application, want=want,
            path=str(n.path), own=own, siblings=siblings(), updates=list(vers), dlc=list(dlc))
        n.apart = set(apart)
        if error: raise BuildError(error)
    except BuildError:
        if n is not None: n.close()
        raise
    except (pack_nup.Error, OSError) as e:
        if n is not None: n.close()
        raise BuildError(_selection('nup_error', message=str(e), count=len(paths))) from e
    return app, dict(base=base, updates=[(v, vers[v]) for v in updates],
                     dlc=[(tid, None, dlc[tid]) for tid in addons], nup=n)


"#;

const DUMP: &str = r#"def scan_dump(dump, want=None, package='', program=None, packed_with=None):
    try:
        app, vers, dlc, base, aoc_base, progs, ids = pack_dump.inventory(dump)
        plan = _selection('programs', path=dump, ids=list(ids.items()), want=want,
                          program=str(program) if program is not None else None)
        sel, under = None, False
        if plan is None:
            pid, base, updates = pack_dump.select_versions(app, base, vers, package)
        else:
            sel, pid, siblings, follow = plan
            index, under = _feo_program_lookup('dump', pid, siblings=siblings, follow=follow,
                                               base=app, packed_with=packed_with)
            if index is not None: sel = index
            pid, base, updates = ids[sel], progs[sel], []
    except pack_dump.Error as e: raise BuildError(str(e)) from e
    layer, siblings = _selection('dump', app=app, want=want, pid=pid, path=dump, package=package or '',
                                 selected=sel, under=under, first=progs.get(0))
    fam = dict(base=base, updates=updates, dlc=[(tid, None, roms) for tid, roms in dlc.items()],
               dump=True, aoc_base=aoc_base)
    if layer: fam['under'] = Path(layer)
    if siblings: fam['sibling_romfs'] = {i: Path(p) for i, p in siblings}
    return pid, fam


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, stop, body) in [
        ("def nsp_versions(fam):", "def _version_plan(", VERSIONS),
        (
            "def pick_nsps(fam, have, versions):",
            "def same_build(",
            PICKS,
        ),
        (
            "def scan_nup(paths, want=None, program=None, packed_with=None):",
            "def romfs_progress(",
            NUP,
        ),
        (
            "def scan_dump(dump, want=None, package='', program=None, packed_with=None):",
            "def extract_dump(",
            DUMP,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1 && driver.matches(stop).count() == 1,
            "Unexpected selector hook {start}"
        );
        let first = driver.find(start).context("Missing selector hook")?;
        let end = first
            + driver[first..]
                .find(stop)
                .context("Missing selector boundary")?;
        driver.replace_range(first..end, body);
    }
    let code = crate::hash(include_bytes!("../../packer/src/driver_selection.rs"));
    let profiles = crate::hash(include_bytes!("../../packer/src/profile_programs.rs"));
    driver.push_str(&format!("\n# feo program selection {code} {profiles}\n"));
    Ok(())
}
