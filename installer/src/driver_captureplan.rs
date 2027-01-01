//! The two capture families share one set of host and publication callbacks.
//! Keep the original capture inventory hooks, process group and cleanup guards.
use anyhow::{Context, Result, ensure};

const BOOT: &str = r#"def boot_mac(host, patched, henv, rd, log, secs, done=lambda: False, *, group=False):
    t0 = time.time()
    with open(log, 'w') as f, contextlib.ExitStack() as stack:
        argv, interval, grace = _driver_plan('captureplan', op='boot', host=str(host), patched=str(patched), group=bool(group))
        options = dict(env=henv, cwd=rd, stdout=f, stderr=subprocess.STDOUT)
        owner = stack.enter_context(proc_group.Group(argv, **options)) if group else None
        p = owner.p if owner else subprocess.Popen(argv, **options)
        try:
            while not done() and p.poll() is None and time.time() - t0 < secs: time.sleep(interval)
        finally:
            rc = p.poll()
            if owner: owner.stop()
            elif rc is None:
                p.terminate()
                try: p.wait(grace)
                except subprocess.TimeoutExpired: p.kill(); p.wait()
    return rc


"#;

const SESSION: &str = r#"def _capture_session(repo, folder, patched, work, env, logs, g, api, want, plan, default_keys=''):
    glslc = api == 'glslc'
    if plan.get('reuse') is not None:
        say(plan['reuse'])
        PROG.end('reused')
        return None if glslc else Path(plan['output'])
    if glslc:
        route = g.get('glslc_capture_route', '')
        if route:
            raw, _, inputs = route.partition('\t')
            route = (str(int(raw)) if raw.isdecimal() else '0', inputs)
        plan = _driver_plan('captureplan', op='glslc', work=work, plan=plan, route=route or None, keys=GLSLC_KEYS)
        if 'error' in plan: raise BuildError(f"{g.id}: {plan['error']}")
    renderer = plan['renderer']
    if renderer: require_glslang(env)
    PROG.set(step='building the Mac host')
    host = build_mac_host(repo, Path(plan['host']), env, logs, g)
    d = folder()
    cap, rd, log = (Path(plan[k]) for k in ('partial', 'run', 'log'))
    gl_cap = Path(plan['supplemental']) if plan['supplemental'] else None
    for path in plan['remove']: rmtree(Path(path))
    for path in plan['create']: Path(path).mkdir(parents=True)
    henv = dict(env, **plan['env'])
    if not glslc:
        henv['DM_ROMFS'] = str(rfs.source(d))
        if route := g.get(f'{api}_capture_route', '') or default_keys: henv['DM_KEYS'] = route
    if plan['map']:
        shmap = g.table('shader_map.tsv')
        if plan['observation']:
            path, text = plan['observation']
            shmap = Path(path)
            shmap.write_text(text, encoding='utf-8')
        henv['DM_NVN_SHMAP'] = str(shmap)
    if glslc: henv['DM_ROMFS'] = str(rfs.source(d))
    if renderer:
        cmd = [*renderer['prefix'], str(rfs.source(d)), renderer['job']]
        r = subprocess.run(cmd, capture_output=True, text=True)
        note = _driver_plan('captureplan', op='renderer', code=r.returncode, stdout=r.stdout if r.returncode != 1 else '',
                            stderr=r.stderr if r.returncode not in (0, 1) else '')
        if note:
            henv['DM_GL_RENDERPROGS'] = renderer['job']
            say(note)
    PROG.set(step='booting the game', done=0, total=plan['total'], unit='shaders')
    say(plan['note'])
    t0 = changed = time.time()
    last = 0
    def done():
        nonlocal last, changed
        if glslc: n, complete = _capture_driver('poll', cap=cap, want=want)
        else: n = len(capture_done(cap, api) & want) if want else _capture_read(api + '-count', cap)
        PROG.set(done=n)
        if glslc: return complete
        if not want and n != last: last, changed = n, time.time()
        return _driver_plan('captureplan', op='poll', required=len(want or ()), done=n, compiler=cap if renderer else None,
                             elapsed=time.time() - changed if n and not want else 0)
    try:
        seconds = int(plan['seconds']) if plan.get('seconds') else (GLSLC_SECS if glslc else CAPTURE_SECS)
        rc = boot_mac(host, patched, henv, rd, log, seconds, done, **plan['options'])
        if glslc:
            result = _capture_driver('finish', cap=cap, want=want, log=log, exited=rc is not None, explicit=plan['seconds'] is not None)
        else:
            got = capture_done(cap, api)
            pending = list(cap.glob('*.tmp')) if renderer else []
            result = _driver_plan('captureplan', op='finish', required=len(want or ()), count=len(got), matched=len(got & want) if want else 0,
                                   table=CAPTURES[api]['table'], log=log, pending=bool(pending), exited=rc is not None)
            for path in pending: path.unlink()
        if result['stopped']: host_stopped(log, rc, time.time() - t0)
        if result['error']:
            PROG.end(ok=False)
            _capture_diagnostic(log)
            raise BuildError(result['error'])
        if result['extra']: say(result['extra'])
        if gl_cap is not None: _finish_glslc_gl_capture(gl_cap, d, g)
        output = Path(plan['output'])
        if result['observed']: rmtree(cap)
        else: swap_in(cap, output)
        rmtree(rd)
        if result['observed']:
            PROG.end(result['summary'])
            say(result['note'])
            return set(result['observed'])
        PROG.end(f'{result["summary"]} in {hms(time.time() - t0)}')
        if not glslc: return output
    finally:
        if gl_cap is not None and gl_cap.exists(): rmtree(gl_cap)


def capture_glslc(repo, dirs, pkg_ver, patched, work, env, logs, g, *, capture_gl=False):
    want = list(glslc_wanted(g) or ())
    PROG.stage('GLSLC capture')
    plan = _capture_driver('schedule', dirs=list(dirs.items()), package=pkg_ver, want=want,
                           work=work, logs=logs, supplemental=bool(capture_gl))
    return _capture_session(repo, lambda: dirs[pkg_ver], patched, work, env, logs, g, 'glslc', want, plan)


"#;

const SOURCES: &str = r#"def capture_shaders(repo, d, patched, work, env, logs, g, api, msl=None, aoc=None, default_keys=''):
    source = CAPTURES[api]
    want = capture_wanted(g, api)
    PROG.stage(f'{source["name"]} shader capture')
    ready = bool(want and capture_done(d / f'{api}_capture', api) >= want)
    spec = dict(api=api, folder=d, logs=logs, required=len(want or ()), complete=ready, python=sys.executable,
                msl=msl or None, aoc=aoc or None, **source)
    plan = _driver_plan('captureplan', op='sources', repo=repo, work=work, spec=spec)
    return _capture_session(repo, lambda: d, patched, work, env, logs, g, api, want, plan, default_keys)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_captureplan.rs"));
    let session = format!("# feo shader capture session {stamp}\n{SESSION}");
    ensure!(
        !driver.contains("# feo shader capture session "),
        "Duplicate capture session adapter"
    );
    for (start, end, replacement) in [
        (
            "def boot_mac(host, patched, henv,",
            "# feo GLSLC capture ",
            BOOT,
        ),
        (
            "def capture_glslc(repo, dirs, pkg_ver,",
            "def check_glslc_coverage(",
            session.as_str(),
        ),
        (
            "def capture_shaders(repo, d, patched,",
            "# ---- A provisional profile after the rewrite:",
            SOURCES,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1 && driver.matches(end).count() == 1,
            "Unexpected shader session hook {start}"
        );
        let at = driver
            .find(start)
            .context("Missing shader capture session")?;
        let stop = at
            + driver[at..]
                .find(end)
                .context("Missing shader session boundary")?;
        driver.replace_range(at..stop, replacement);
    }
    Ok(())
}
