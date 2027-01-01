// SPDX-License-Identifier: MIT
//! Share a tools session for the life of a build. Compiler and prewarm
//! retries use their existing pipe instead of a process per attempt.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"def _tool_call(op, *args):
    if op == 'free': return vol_space.free_bytes(Path(args[0]))
    if op == 'raw': return vol_space.raw_free_bytes(Path(args[0]))
    if op == 'candidate':
        if vol_space.fs_type(args[0]) not in vol_space.SLOW_SCRATCH_FS:
            return vol_space.free_bytes(args[0])
    elif op == 'say': _say(args[0])
    elif op == 'exit': sys.exit(args[0])
    elif op == 'version':
        r = subprocess.run(args[0], capture_output=True, text=True)
        return r.returncode, r.stdout or '', getattr(r, 'stderr', '') or ''
    elif op == 'minimum':
        return subprocess.run(args[0], capture_output=True, text=True, check=True).stdout
    elif op == 'run':
        cmd, path, work, mode = args
        with Path(path).open(mode) as log:
            return subprocess.run(cmd, stdout=log, stderr=subprocess.STDOUT, env=dict(os.environ, TMPDIR=work)).returncode
    elif op == 'replace':
        try: os.replace(*map(Path, args)); return True
        except OSError as e:
            if e.errno != errno.EXDEV: raise
            return False
    elif op == 'copy':
        try: shutil.copyfile(*map(Path, args))
        except OSError as e: return str(e)
    else: raise ValueError('Unexpected Metal tool callback')


_tool_session = threading.local()


def _metal_reply(proc, value, callback=None):
    while True:
        proc.stdin.write(json.dumps(value, separators=(',', ':')).encode() + b'\n')
        proc.stdin.flush()
        line = proc.stdout.readline()
        if not line: raise ValueError('Incomplete Metal compiler session')
        op, *args = json.loads(line)
        if op == 'tool': value = _tool_call(*args)
        elif op == 'say': value = _say(*args)
        elif callback is None or op in ('done', 'failed'): return op, args
        else: value = callback(op, *args)


def _tool_process():
    return subprocess.Popen([_FEO_PACK, 'pso-tools'], stdin=subprocess.PIPE, stdout=subprocess.PIPE)


def _tool(op, owner=None, **fields):
    worker = owner or getattr(_tool_session, 'worker', None)
    request = dict(op=op, **fields)
    if worker is None:
        with _tool_process() as proc:
            try: action, args = _metal_reply(proc, request)
            finally: proc.communicate()
    else: action, args = worker._request(request)
    if action == 'done': return args[0]
    if action == 'exit': sys.exit(args[0])
    if action == 'compile_failed': raise CompileFailed(args[0])
    if action == 'isolate_failed': raise IsolateFailed(args[0])
    if action == 'error': raise OSError(args[0])
    raise ValueError('Unexpected Metal tool reply')


def clear_temporaries(work):
    _tool('clear', work=str(work))


"#;

const TOOLS: &str = r#"def tool_version(platform):
    version = _tool('version', platform=platform)
    if version is None: raise IndexError('list index out of range')
    return version


def os_min_default(platform):
    return _tool('minimum', platform=platform)


def _trial(js, part, work, arch, platform, osmin, count):
    return dict(script=str(js), dst=str(part), work=str(work), arch=arch, platform=platform, osmin=osmin, count=count)


def compile_archive(js, part, work, arch, platform, osmin, count):
    _tool('compile', **_trial(js, part, work, arch, platform, osmin, count))


"#;

const PACK: &str = r#"def _pieces(pieces, dst, work, arch, platform):
    return dict(paths=list(map(str, pieces)), dst=str(dst), work=str(work), arch=arch, platform=platform)


def pack_pieces(pieces, dst, work, arch, platform):
    _tool('pack', **_pieces(pieces, dst, work, arch, platform))


"#;

const SCRATCH: &str = r#"def publish(src, dst):
    _tool('publish', src=str(src), dst=str(dst))


def _space(need):
    return dict(need=need, roots=[(os.environ.get('WORK') or '').strip(), tempfile.gettempdir()])


def local_scratch_root(need=0):
    root = _tool('root', **_space(need))
    return Path(root) if root else None


class Scratch:
    def __init__(self, work):
        self.work = Path(work)
        self.fs = vol_space.fs_type(self.work)
        self.slow = self.fs in vol_space.SLOW_SCRATCH_FS
        self._lock = threading.Lock()
        self._proc = None
        self._broken = False

    def __enter__(self):
        self._previous = getattr(_tool_session, 'worker', None)
        _tool_session.worker = self
        return self

    def __exit__(self, *_):
        _tool_session.worker = self._previous
        self.close()

    def _request(self, request):
        with self._lock:
            if self._broken: raise ValueError('Interrupted Metal scratch session')
            if self._proc is None: self._proc = _tool_process()
            try: return _metal_reply(self._proc, request)
            except BaseException:
                # Other threads still own leases until the pool drains.
                self._broken = True
                raise

    def close(self):
        with self._lock:
            proc, self._proc, self._broken = self._proc, None, False
            if proc is not None:
                with proc: proc.communicate()

    def sub(self, name, need=0):
        if not self.slow: return None
        folder = _tool('lease', owner=self, work=str(self.work), fs=self.fs, name=name, space=_space(need))
        return Path(folder) if folder else None


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        ("def clear_temporaries(", "def _feo_archive_keys(", BRIDGE),
        ("def tool_version(", "class CompileFailed(", TOOLS),
        ("def pack_pieces(", "def _feo_compiler(", PACK),
        ("def publish(src, dst):", "def _feo_libraries(", SCRATCH),
        (
            "    with subprocess.Popen([_FEO_PACK, *command],",
            "        finally:\n            if proc.poll() is None: proc.kill()",
            r#"    with subprocess.Popen([_FEO_PACK, *command], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        try:
            op, args = _metal_reply(proc, request, callback)
            if op == 'failed':
                if command == ('pso-warm',): raise PrewarmFailed(args[0])
                sys.exit(args[0])
            if op != 'done' or proc.wait(): raise ValueError('Incomplete Metal compiler session')
            return args
"#,
        ),
        (
            "            try: compile_archive(js, part, work,",
            "        elif op == 'save':",
            "            return _trial(js, part, work, arch, platform, osmin, *args)\n",
        ),
        (
            "        elif op == 'merge': pack_pieces(pieces,",
            "\n",
            "        elif op == 'merge': return _pieces(pieces, part, work, arch, platform)",
        ),
        (
            "            try: compile_archive(*map(Path, args[:3])",
            "        elif op == 'sparse':",
            "            return _trial(*args[:3], arch, platform, osmin, args[3])\n",
        ),
        (
            "            pieces, part, folder = args",
            "        elif op == 'pack':",
            "            return _pieces(*args, arch, platform)\n",
        ),
        (
            "        publish(Path(staged), dst)\n",
            "        return list(map(tuple, omitted))",
            "",
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal tools marker {start}"
        );
        let first = script.find(start).context("Missing Metal tools marker")?;
        let last = first
            + script[first..]
                .find(end)
                .with_context(|| format!("Missing Metal tools boundary {end}"))?;
        ensure!(first < last, "Invalid Metal tools boundary");
        script.replace_range(first..last, body);
    }
    Ok(())
}
