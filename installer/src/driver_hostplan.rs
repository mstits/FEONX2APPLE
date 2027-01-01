//! Keep the Mac host, capture and process hooks live for callers. Rust owns
//! their file staging, archive decisions, and publication diagnostics.
use anyhow::{Context, Result, ensure};

const ENV: &str = r#"def _host_plan(op, stage='hostplan', **facts):
    value = _driver_plan(stage, op=op, **facts)
    if isinstance(value, dict) and 'errno' in value:
        raise OSError(value['errno'], os.strerror(value['errno']), value['path'])
    return value


def _env_text(path):
    return _host_plan('text', file=Path(os.path.expanduser(path)))


def env_file_pairs(path):
    return dict(_host_plan('environment', 'mac', file=Path(os.path.expanduser(path))))


def build_env_file(work, env_file, motion):
    if motion: return env_file
    return _host_plan('environment', 'mac', work=work, file=Path(os.path.expanduser(env_file)) if env_file else None)


"#;

const FONTS: &str = r#"    source = _host_plan('font_key', source=Path(plan['source']))
    key = fingerprint(('files', list(map(Path, plan['files']))), tuple(source))
    if _host_plan('prepare_fonts', work=work, key=key):
        run(plan['command'], Path(plan['log']), env=env)
        _host_plan('publish_fonts', work=work, key=key)
    PROG.end(str(host))
    return host, Path(plan['font'])


"#;

const PATHS: &str = r#"    capture = _host_plan('run_paths', 'mac', work=work, game=game, partial=bool(partial), jit=bool(jit))
    play = _host_plan('play', capture=prepare_jit_capture(Path(capture), patched, g)) if capture else None
"#;

const PROBE: &str = r#"    tool, mode = _host_plan('probe', pack=_FEO_PACK)
    try: return _feo_command(Path(tool), mode)
    except BuildError as e: raise BuildError(_host_plan('probe_error', message=str(e))) from e


"#;

const PIPELINE: &str = r#"        if not ask('gpus', gpus=gpus or ''):
            say(_host_plan('disabled'))
            return None
        try: here = mac_gpu_arch(work, env, logs)
        except BuildError:
            if not gpus: raise
            here = None
        task = ask('pso', gpus=gpus or '', here=here, game=g.id, work=work, lib=lib,
                   pairs=g.table('shader_pairs.tsv'), supplemental=g.table('pso_pairs.tsv'), host=host or None)
        plan = _host_plan('pipeline', python=py, repo=repo, logs=logs, task=task)
        if plan['warning']: say(plan['warning'])
        PROG.add(1); PROG.stage('Pipeline archive', step=plan['step'])
        def pso_line(line):
            if line.startswith('[RED]'): say(line)
            elif report := ask('pso_line', line=line): PROG.set(**report)
        failed = run(plan['command'], Path(plan['log']), env=env, fatal=False, on_line=pso_line)
        size = None if failed else ask('archive', out=Path(plan['out']))[1]
        note, flags, message, path = _host_plan('archive', work=work, logs=logs, arch=plan['arch'], failed=bool(failed), size=size)
        PROG.end(note, **flags)
        if message: say(message)
        return Path(path) if path else None


"#;

const PUBLISH: &str = r#"    reused = False
    def line(text):
        nonlocal reused
        step, reused = _host_plan('app_line', line=text, reused=reused)
        if step is not None: PROG.set(step=step)
    run(plan['command'], Path(plan['log']), env=env, on_line=line)
    exists = Path(plan['check']).is_file()
    PROG.end(_host_plan('published', out=out, exists=exists, size=tree_size(out)[1] if exists and not reused else None))


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    const PREFIX: &str = "# feo Mac host staging ";
    ensure!(
        !driver.contains(PREFIX),
        "Duplicate Mac host staging adapter"
    );
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_hostplan.rs"));
    let env = format!("{PREFIX}{stamp}\n{ENV}");
    for (begin, end, body) in [
        ("def _env_text(path):", "def mac_host(", env.as_str()),
        (
            "    font, stamp, src = (Path(plan[k])",
            "def mac_run(",
            FONTS,
        ),
        (
            "    paths = _driver_plan('mac', op='run_paths'",
            "    text = _env_text(env_file)",
            PATHS,
        ),
        (
            "    try: return _feo_command(_FEO_PACK.parents[1] / 'host/feo-compile'",
            "def has_mtl4a(",
            PROBE,
        ),
        (
            "        if not ask('gpus', gpus=gpus or ''):",
            "def mac_app_name(",
            PIPELINE,
        ),
        (
            "    Path(cfg['settings']).parent.mkdir(",
            "    run(cfg['command'], Path(cfg['log'])",
            "    _host_plan('settings', work=work)\n",
        ),
        (
            "    unchanged = False\n    def line(ln):",
            "def last_build_path(",
            PUBLISH,
        ),
    ] {
        ensure!(
            driver.matches(begin).count() == 1,
            "Unexpected Mac host stage {begin}"
        );
        let start = driver.find(begin).context("Missing Mac host hook")?;
        let stop = start
            + driver[start..]
                .find(end)
                .context("Missing Mac host stage end")?;
        driver.replace_range(start..stop, body);
    }
    Ok(())
}
