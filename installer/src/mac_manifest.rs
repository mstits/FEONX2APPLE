//! Keep recursive builds and live Game instances in the driver. Rust owns
//! sibling selection, manifest formats, profile rows, and atomic publication.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "def set_keys(",
            "\nCHAIN_H = ",
            r#"def _mac_manifest(action, **request):
    try:
        proc = subprocess.run([_FEO_PACK, 'mac-manifest', action],
                              input=json.dumps(request, default=os.fspath, separators=(',', ':')),
                              capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if proc.returncode: raise BuildError(proc.stderr.strip().removeprefix('Error: ') or 'Mac manifest failed')
    try: return json.loads(proc.stdout)
    except ValueError as e: raise BuildError('Invalid Mac manifest response') from e


def set_keys(g, changes, section, edit=None):
    # The callback may add changes. Send the original rows for a conflict
    # check so a hand edit during a module survey cannot be overwritten.
    before = (g.dir / 'game.tsv').read_text(encoding='utf-8').splitlines() if edit else None
    after = edit(before.copy()) if edit else None
    _mac_manifest('keys', folder=g.dir, changes=list(changes.items()), section=section, before=before, after=after)
    return type(g)(g.dir)


def provisional_prep(py, repo, env, logs, g):
    _mac_manifest('prep', folder=g.dir, seed=repo / 'dm/games' / g.id / 'pso_manifest.tsv.gz', tables=EMPTY_TABLES)

"#,
        ),
        (
            "def finalize_provisional_programs(",
            "\ndef _sibling_present(",
            r#"def finalize_provisional_programs(g, runs, provisional):
    if not (provisional and runs) or g.get('programs', ''): return g
    value = _mac_manifest('profile', folder=g.dir,
                          entries=[(n, run.get('profile'), run.get('tid')) for n, run in runs.items()])
    if value: say(f'provisional profile programs: {value}')
    return type(g)(g.dir)

"#,
        ),
        (
            "    if g.get('programs', ''):\n        base_tid = ",
            "    runs, saved = {}, PROGRAM_INDEX",
            r#"    declared = g.get('programs', '')
    if not declared and not (provisional and discovered): return {}
    auto = not declared
    inputs = [(n, bool(info and info.get('in_base')), bool(info and info.get('in_update')))
              for n, info in discovered.items()] if auto else []
    plan = _mac_manifest('targets', declared=declared, base=app if app is not None else g.title_id, discovered=inputs)
    targets = [(n, base_only) for n, optional_pid, base_only in plan
               if optional_pid is None or _sibling_present(n, optional_pid, fam, nsp_dir)]
    if not targets: return {}
"#,
        ),
        (
            "        for n, info in targets:",
            "            say(f'==== program {n}')",
            "        for n, base_only in targets:\n",
        ),
        (
            "            if auto and info and info.get('in_base') and not info.get('in_update'):",
            "                sub.package = ",
            "            if base_only:\n",
        ),
        (
            "def write_mac_programs(",
            "\nMTL_ARCH_M = ",
            r#"def write_mac_programs(first, runs):
    if not runs: return None
    rows = [(n, r['arg'], r['cwd'], [(k, str(v)) for k, v in r['env'].items()])
            for n, r in [(0, first), *runs.items()]]
    return Path(_mac_manifest('programs', host=first['host'], rows=rows))


def mac_programs(args, g, first):
    return write_mac_programs(first, other_programs(args, g, first))

"#,
        ),
        (
            "def last_build_path(",
            "\ndef find_repo(",
            r#"def last_build_path(app):
    return Path(_mac_manifest('path', app=app))


def save_last_build(app, input_path, **options):
    # The app is already built. A read-only or missing settings directory
    # must not turn successful publication into a failed build.
    try: _mac_manifest('last', app=app, source=input_path, options=options)
    except BuildError: pass

"#,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected Mac manifest hook {start:?}"
        );
        let first = driver.find(start).unwrap();
        let last = first
            + driver[first..]
                .find(end)
                .context("Missing Mac manifest boundary")?;
        driver.replace_range(first..last, body);
    }
    Ok(())
}
