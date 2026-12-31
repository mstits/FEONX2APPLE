//! The source fingerprint and optional profile inputs stay in the pinned
//! driver. Delegate both rewrite paths to one ordered Rust dispatch plan.
use anyhow::{Context, Result, ensure};

const DISPATCH: &str = r#"def _dispatch_modules(py, repo, src, out, logs, env, mods, key, *, arm32=False, workers=None,
                      manifest=None, nros=0, ready=True, extra=None):
    data = dict(python=str(py), repo=str(repo), logs=str(logs), modules=list(mods), nros=nros,
                sources=list(map(str, src.values())), key=key, ready=ready)
    has_manifest = manifest is not None and manifest.is_file()
    plan = _feo_rewrite_plan(out, src, has_manifest, arm32, workers, dispatch=data)
    if plan['commands'] is None: return plan['status']
    if arm32: ensure_arm32_xlate(repo, out.parent, logs)
    tmp, kf = Path(plan['staging']), Path(plan['stamp'])
    rmtree(tmp); tmp.mkdir(parents=True); logs.mkdir(parents=True, exist_ok=True)
    if has_manifest: shutil.copyfile(manifest, tmp / 'nro.tsv')
    queue = {c['name']: c for c in plan['commands']}
    if extra:
        for name, args in extra.items(): queue[name]['argv'].extend(args)
    tool = plan['tool']
    child = {**env, plan['env'][0]: plan['env'][1]} if plan['env'] else env
    PROG.set(step=plan['step'], done=0, total=len(queue), unit='modules')
    try:
        proc_group.run_parallel(list(queue), plan['parallel'], lambda m: queue[m]['argv'],
                                lambda m: Path(queue[m]['log']), env=child, tool=tool,
                                on_done=lambda done: PROG.set(done=done))
    except proc_group.ParallelError as e:
        PROG.end(ok=False)
        with open(e.log, errors='replace') as lf: tail = ''.join(collections.deque(lf, maxlen=40)).rstrip('\n')
        PROG.say(f'---- last lines of {e.log} ----\n' + tail)
        why = (f'{tool} exit code {e.returncode} on {e.item}' if e.returncode or arm32
               else f'{tool} exited on {e.item}, but {proc_group.describe(e.stragglers)} still ran {e.drain:g} s later and was stopped: what it writes may be incomplete')
        raise BuildError(f'{why} (full output: {e.log})') from None
    missing = missing_rewrite_outputs(tmp, queue, has_manifest, arm32=arm32)
    if missing:
        PROG.end(ok=False)
        raise BuildError(f'{tool} finished without expected outputs: {", ".join(missing)}')
    rmtree(kf); swap_in(tmp, out); kf.write_text(f'{key}\n')
    return plan['status']


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (from, to) in [
        (
            "def _feo_rewrite_plan(dst, names, manifest, arm32=False, workers=None):",
            "def _feo_rewrite_plan(dst, names, manifest, arm32=False, workers=None, *, dispatch=None):",
        ),
        (
            "    try:\n        child = subprocess.run([_FEO_PACK, 'rewrite-plan'], input=json.dumps(data),",
            r#"    mode = 'rewrite-plan'
    if dispatch is not None: mode, data = 'driver-modules', dict(dispatch, job=data)
    try:
        child = subprocess.run([_FEO_PACK, mode], input=json.dumps(data),"#,
        ),
        (
            "    kf = out.with_name(out.name + '.key')\n    if is_arm32:",
            "    if is_arm32:",
        ),
    ] {
        ensure!(
            driver.matches(from).count() == 1,
            "Unexpected module rewrite boundary {from}"
        );
        *driver = driver.replacen(from, to, 1);
    }
    let entry = "def rewrite(py, repo, exe_dir,";
    ensure!(
        driver.matches(entry).count() == 1,
        "Unexpected module entry"
    );
    driver.insert_str(driver.find(entry).unwrap(), DISPATCH);
    for (first, next, body) in [
        (
            "        cores, _, missing = _feo_rewrite_plan(out, names, False, True)",
            "    resolved_cheat = None",
            r#"        PROG.end(_dispatch_modules(py, repo, src, out, logs, env, mods, key, arm32=True))
        return g
"#,
        ),
        (
            "    cores, jobs, missing = _feo_rewrite_plan(out, names, manifest.is_file(), workers=workers)",
            "    if 'main' in src:\n        _stage_bundled_cheats(",
            r#"    status = _dispatch_modules(py, repo, src, out, logs, env, mods, key, workers=workers,
                               manifest=manifest, nros=len(nros),
                               ready=resolved_cheat is None or (out / 'cheat_trampolines.tsv').is_file(),
                               extra={'main': ['--cheat-file', str(resolved_cheat)]} if resolved_cheat is not None else None)
"#,
        ),
        (
            "    PROG.end(', '.join(mods) + (f' and {len(nros)} NROs' if nros else ''))",
            "\n    return g",
            "    PROG.end(status)",
        ),
    ] {
        ensure!(
            driver.matches(first).count() == 1,
            "Unexpected rewrite stage {first}"
        );
        let start = driver.find(first).unwrap();
        let end = start
            + driver[start..]
                .find(next)
                .context("Missing module rewrite boundary")?;
        driver.replace_range(start..end, body);
    }
    Ok(())
}
