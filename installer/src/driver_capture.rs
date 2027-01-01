//! Install the native capture planner after capture_plan's inventory reader.
//! Preserve the host callbacks and publication/rollback operations.
use anyhow::{Context, Result, ensure};

const DIAGNOSTIC: &str = r#"def _capture_driver(op, **facts):
    return _driver_plan('capture', op=op, **facts)


def _capture_diagnostic(log, stopped=None):
    line = _capture_driver('diagnostic', log=log, stopped=stopped)
    if isinstance(line, int): raise OSError(line, os.strerror(line), os.fspath(log))
    PROG.say(line)


def host_stopped(log, rc, secs):
    _capture_diagnostic(log, [rc, secs])


"#;

const RECORD: &str = r#"def record_gl_capture(g, cap, reason='during GLSLC boot'):
    names, text = _capture_driver('record', cap=cap, reason=reason)
    if text is not None: atomic_text(g.dir / 'gl_capture.tsv', text)
    return names


"#;

const SCHEDULE: &str = r#"def _finish_glslc_gl_capture(gl_cap, d, g):
    plan = _capture_driver('supplemental', cap=gl_cap, folder=d)
    if plan is None:
        rmtree(gl_cap)
        return []
    for name in plan['remove']: rmtree(gl_cap / os.fsdecode(bytes(name)))
    output = Path(plan['output'])
    swap_in(gl_cap, output)
    record_gl_capture(g, output)
    say(plan['note'])
    return plan['names']


def capture_glslc(repo, dirs, pkg_ver, patched, work, env, logs, g, *, capture_gl=False):
    want = list(glslc_wanted(g) or ())
    PROG.stage('GLSLC capture')
    plan = _capture_driver('schedule', dirs=list(dirs.items()), package=pkg_ver, want=want,
                           work=work, logs=logs, supplemental=bool(capture_gl))
    if plan['reuse'] is not None:
        say(plan['reuse'])
        PROG.end('reused')
        return
"#;

const STAGE: &str = r#"    d = dirs[pkg_ver]
    cap, rd, log = (Path(plan[k]) for k in ('partial','run','log'))
    gl_cap = Path(plan['supplemental']) if plan['supplemental'] else None
    rmtree(cap); rmtree(rd)
    if gl_cap is not None: rmtree(gl_cap); gl_cap.mkdir(parents=True)
    for s in ('save', 'temp'): (rd / s).mkdir(parents=True)
    shmap = g.table('shader_map.tsv')
    if plan['observation']:
        shmap = Path(plan['observation'][0])
        shmap.write_text(plan['observation'][1], encoding='utf-8')
"#;

const POLL: &str = r#"    PROG.set(step='booting the game', done=0, total=plan['total'], unit='shaders')
    say(plan['note'])
    t0 = time.time()
    def done():
        count, complete = _capture_driver('poll', cap=cap, want=want)
        PROG.set(done=count)
        return complete
    try:
"#;

const FINISH: &str = r#"        result = _capture_driver('finish', cap=cap, want=want, log=log, exited=rc is not None, explicit=bool(route))
        if result['stopped']: host_stopped(log, rc, time.time() - t0)
        if result['error']:
            PROG.end(ok=False)
            _capture_diagnostic(log)
            raise BuildError(result['error'])
        if result['extra']: say(result['extra'])
        if gl_cap is not None: _finish_glslc_gl_capture(gl_cap, d, g)
        if result['observed']:
            rmtree(cap); rmtree(rd)
            PROG.end(result['summary'])
            say(result['note'])
            return set(result['observed'])
        swap_in(cap, Path(plan['output'])); rmtree(rd)
        PROG.end(f'{result["summary"]} in {hms(time.time() - t0)}')
    finally:
        if gl_cap is not None and gl_cap.exists(): rmtree(gl_cap)


def check_glslc_coverage(observed, g):
    say(_capture_driver('coverage', observed=list(observed or ()), available=list(shader_keys(g)) if observed else []))


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def host_stopped(log, rc, secs):")
        .context("Missing capture diagnostic")?;
    let end = start
        + driver[start..]
            .find("UE_DECODE_SECS = ")
            .context("Missing GLSLC boundary")?;
    let mut body = driver[start..end].to_owned();
    // Keep the pre-existing input route, host environment and invocation
    // verbatim. Replace only the surrounding capture decisions.
    for (hook, boundary, replacement) in [
        ("def host_stopped(", "def gl_capture_keys(", DIAGNOSTIC),
        (
            "def record_gl_capture(",
            "def glslc_log_saw_gl_shaders(",
            RECORD,
        ),
        (
            "def _finish_glslc_gl_capture(",
            "    secs, keys, keyboard =",
            SCHEDULE,
        ),
        (
            "    d = dirs[pkg_ver]; cap, rd, log =",
            "    henv = dict(env,",
            STAGE,
        ),
        (
            "    PROG.set(step='booting the game',",
            "        rc = boot_mac(",
            POLL,
        ),
        ("        got = glslc_done(cap)\n", "", FINISH),
    ] {
        let mut hits = body.match_indices(hook);
        let (at, _) = hits
            .next()
            .with_context(|| format!("Missing GLSLC hook {hook}"))?;
        ensure!(hits.next().is_none(), "Ambiguous GLSLC hook {hook}");
        let to = if boundary.is_empty() {
            body.len()
        } else {
            at + body[at..]
                .find(boundary)
                .with_context(|| format!("Missing GLSLC boundary {boundary}"))?
        };
        body.replace_range(at..to, replacement);
    }
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_capture.rs"));
    let reader = crate::hash(include_bytes!("../../packer/src/capture_plan.rs"));
    driver.replace_range(
        start..end,
        &format!("# feo GLSLC capture {stamp} {reader}\n{body}"),
    );
    Ok(())
}
