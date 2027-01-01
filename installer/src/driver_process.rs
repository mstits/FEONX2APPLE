//! Keep signal-sensitive group I/O and Python's injectable rename hooks.
//! The in-process module plans one publication or one failed group, never
//! one call per output line.
use anyhow::{Context, Result, ensure};

const RUN: &str = r#"def _process(op, **fields):
    return _driver_plan('process', op=op, **fields)


def run(cmd, log, env=None, cwd=None, on_line=None, ok=(), fatal=True):
    """Log the group live. Interrupts and write failures must reach Group.__exit__."""
    cmd = list(map(str, cmd))
    log.parent.mkdir(parents=True, exist_ok=True)
    tail = collections.deque(maxlen=40)
    with open(log, 'w') as f, proc_group.Group(cmd, env=env, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as g:
        for line in g.lines():
            f.write(line)
            tail.append(line)
            if on_line:
                try: on_line(line.rstrip('\n'))
                except Exception: pass
        rc = g.finish()
    bad = rc and rc not in ok
    if not bad and not g.stragglers: return 0
    tool = Path(cmd[1] if cmd[0] in (sys.executable, 'bash') else cmd[0]).name
    code, lines, error = _process('outcome', tool=tool, log=log, status=rc if bad else None, fatal=bool(fatal),
                                  tail=list(tail), stragglers=[] if bad else g.stragglers, drain='' if bad else f'{g.drain:g}')
    if error: PROG.end(ok=False)
    for message in lines: PROG.say(message)
    if error: raise BuildError(error)
    return code


"#;

const OBSOLETE: &str = r#"def empty_obsolete(work):
    root = work / OBSOLETE
    if not BUILD_STARTED or not root.is_dir(): return
    try: size = int(_feo_pack('obsolete', work, BUILD_STARTED))
    except (BuildError, ValueError, OSError) as e: say(_process('obsolete', root=root, error=str(e)))
    else:
        if size: say(_process('obsolete', root=root, amount=amount(size, 'B')))


"#;

const PUBLISH: &str = r#"def swap_in(tmp, dst):
    """Recover an interrupted swap and publish only complete outputs."""
    old = dst.with_name(dst.name + '.old.partial')
    paths = tmp, dst, old
    def apply(steps):
        for source, target in steps:
            if target is None: rmtree(paths[source])
            else: paths[source].rename(paths[target])
    before, publish, after = _process('publish', dst=dst, old=old)
    apply(before)
    try: apply(publish)
    except BaseException as e:
        if _process('recover', dst=dst, old=old):
            try: old.rename(dst)
            except OSError as back:
                raise BuildError(_process('recovery_error', dst=dst, old=old, cause=repr(e), back=str(back))) from e
        raise
    apply(after)


"#;

const WORK: &str = r#"@contextlib.contextmanager
def scratch_work(default_dir, gid, environ=None):
    raw = ((os.environ if environ is None else environ).get('WORK') or '').strip()
    if not raw:
        yield default_dir
        return
    path, identity = _feo_space('acquire', root=Path(os.path.expanduser(raw)).absolute(), gid=gid)
    message, parent, name = _process('lease', path=path)
    try:
        say(message)
        yield Path(path)
    finally:
        with contextlib.suppress(BuildError):
            _feo_space('release', root=Path(parent), name=name, identity=identity)


def scratch_environ(tmp, environ=None):
    environ = os.environ if environ is None else environ
    if (environ.get('WORK') or '').strip(): return environ
    fs = vol_space.fs_type(tmp)
    if fs not in SLOW_SCRATCH_FS: return environ
    root = Path(tempfile.gettempdir())
    system = vol_space.fs_type(root)
    path, note = _process('scratch', tmp=tmp, root=root, fs=fs, system_fs=system, required=SCRATCH_GB,
                          available=None if system in SLOW_SCRATCH_FS else free_gb(root))
    if note: say(note)
    return dict(environ, WORK=path) if path else environ


"#;

const ATOMIC: &str = r#"def atomic_text(path, text):
    failure = _process('atomic_text', path=path, text=text)
    if failure:
        number, source, target = failure
        raise OSError(number, os.strerror(number), source, None, target)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_process.rs"));
    let process = format!("# feo process lifecycle {stamp}\n{RUN}");
    ensure!(
        !driver.contains("# feo process lifecycle "),
        "Duplicate process lifecycle adapter"
    );
    for (start, end, body) in [
        (
            "def run(cmd, log, env=None, cwd=None, on_line=None, ok=(), fatal=True):",
            "def _feo_build_inputs(",
            process.as_str(),
        ),
        ("def empty_obsolete(work):", "def rmtree(p):", OBSOLETE),
        ("def swap_in(tmp, dst):", "def free_gb(p):", PUBLISH),
        (
            "@contextlib.contextmanager\ndef scratch_work(default_dir, gid, environ=None):",
            "from functools import cache as _profile_cache",
            WORK,
        ),
        ("def atomic_text(path, text):", "def _mac_manifest(", ATOMIC),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected process lifecycle hook {start}"
        );
        let first = driver
            .find(start)
            .context("Missing process lifecycle hook")?;
        let last = driver[first..]
            .find(end)
            .with_context(|| format!("Missing process lifecycle boundary {end}"))?;
        driver.replace_range(first..first + last, body);
    }
    Ok(())
}
