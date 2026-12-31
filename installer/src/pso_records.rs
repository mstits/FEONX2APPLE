//! Keep one records worker per prewarm export, including cache hits and
//! retries. Preserve the pinned helpers for callers outside prewarm_compile.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"_record_worker = threading.local()


@contextlib.contextmanager
def _record_session():
    with subprocess.Popen([_FEO_PACK, 'pso-records'], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        previous = getattr(_record_worker, 'proc', None)
        _record_worker.proc = proc
        try:
            yield
            proc.stdin.close()
            if proc.wait(): raise PrewarmFailed('Error writing Metal prewarm records')
        finally:
            _record_worker.proc = previous
            if proc.poll() is None: proc.kill()


def _record(op, **args):
    payload = dict(op=op, **args)
    proc = getattr(_record_worker, 'proc', None)
    if proc is None: return _feo_pso('pso-records', payload)
    proc.stdin.write(json.dumps(payload, separators=(',', ':')).encode() + b'\n')
    proc.stdin.flush()
    line = proc.stdout.readline()
    if not line: raise PrewarmFailed('Incomplete Metal prewarm records')
    return json.loads(line)


def prewarm_positions(entries):
    entries = list(entries)
    yield from zip(_record('positions', kinds=[e['kind'] for e in entries]), entries, strict=True)


def prewarm_omissions(path):
    rows = _record('omissions', path=str(path))
    return None if rows is None else list(map(tuple, rows))


def prewarm_sparse_fallbacks(path):
    return set(map(tuple, _record('sparse', path=str(path))))


def write_bytes_changed(path, data):
    _record('write', path=str(path), data=data.hex())


def update_prewarm_keys(path, entries):
    _record('keys', path=str(path), keys=[e.get('key') for e in entries])


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        ("def prewarm_positions(", "def _feo_jobs(", BRIDGE),
        (
            "def prewarm_index(",
            "def prewarm_batches(",
            r#"def prewarm_index(path, size):
    return tuple(_record('index', path=str(path), size=size))


"#,
        ),
        (
            "def prewarm_compile(",
            "export_dir, out, archs,",
            "@_record_session()\ndef prewarm_compile(",
        ),
        (
            "            omitted, sparse_fb = ([] if subset",
            "            if omitted is not None:\n",
            r#"            cached = ([], []) if subset else _record('reuse', cache=str(cache), key=bkey)
            omitted, sparse_fb = cached if cached is not None else (None, set())
"#,
        ),
        (
            "                cfailed.write_text((SPARSE_FALLBACK_TAG",
            "                print(f'pso_offline: prewarm:",
            "",
        ),
        (
            "            # Two groups may share a Metal binary",
            "            name = f'{arch}-prewarm-",
            r#"            rows = [(e['kind'], e.get('key'), e.get('sparse_fallback_key')) for e in batch]
            ckeys = arch_dir / _record('publish', cache=str(cache), key=bkey, compiled=cached is None,
                                       n=bi-1, rows=rows, omitted=omitted, sparse=list(sparse_fb), members=job['members'])
            used_stems.update((f'batch-{bi - 1:02d}', ckeys.stem))
"#,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected prewarm record marker {start}"
        );
        let a = script
            .find(start)
            .context("Missing prewarm record marker")?;
        let b = a + script[a..]
            .find(end)
            .with_context(|| format!("Missing prewarm record boundary {end}"))?;
        script.replace_range(a..b, body);
    }
    Ok(())
}
