//! The pinned Python driver owns compiler and scratch callbacks. Keep one
//! Rust scheduler alive across both pools and the final part assignment.
use anyhow::{Context, Result, ensure};

const QUICK: &str = r#"    here = Path(__file__).resolve().parents[2]
    loaded = (getattr(m, '__file__', None) for m in list(sys.modules.values()))
    code = {str(path) for path in (Path(f).resolve() for f in loaded if f) if path.is_relative_to(here)}
    code.add(str(Path(abi.HEADER).resolve()))
    if compute_inputs is None and not a.no_compute:
        compute_inputs = _feo_pso_inputs((), a.shader_map, a.manifest, prewarm=False)[2:4]
    return _feo_pso('pso-build', dict(op='key', image=os.path.realpath(image), root=str(here), code=list(code),
                    pairs=_pair_identity(text)[1:], depth=a.depth, archs=archs, platform=a.platform,
                    computes=None if a.no_compute else (compute_inputs[0], list(compute_inputs[1])),
                    os_min=osmin, toolchain=tv, batch=a.batch_size,
                    parts=[a.part_pipelines or PART_PIPELINES, PART_BYTES, PART_OBJECT_BYTES]))


"#;

const START: &str = r#"    stopped = threading.Event()
    def one(i, state):
        g = groups[i]
        name = g['name']
        if stopped.is_set(): raise concurrent.futures.CancelledError(name)
        span = slice(g['first'], g['end'])
        group, cgroup = (bases[span], []) if g['render'] else ([], computes[span])
        kind = 'render' if group else 'compute'
        index, kind_total = g['number'], g['total']
        kb, ec, sbf = (set(map(tuple, fs)) for fs in state) if state is not None else (None, None, None)
        _say(f'pso_offline: {arch}: {kind} batch {index}/{kind_total}: {f"{len(group)} bases" if group else f"{len(cgroup)} compute pipelines"}, compiling or checking cache')
"#;

const FINISH: &str = r#"        return piece, dict(index=i, failed=fb, kernels=fc, sparse=list(sfb),
                           recovered=list(reused_sparse if reused else (sbf or ())))

    with subprocess.Popen([_FEO_PACK, 'pso-build', 'schedule'], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        def send(value):
            proc.stdin.write(json.dumps(value, separators=(',', ':')).encode() + b'\n')
            proc.stdin.flush()
        def receive():
            line = proc.stdout.readline()
            if not line: raise ValueError('Incomplete Metal build session')
            return json.loads(line)
        try:
            send(dict(bases=bases, computes=computes, sizes=[batch_size, compute_size], workers=[base_jobs, jobs]))
            op, width, groups = receive()
            if op != 'plan': raise ValueError('Missing Metal build plan')
            total = len(groups)
            names = {g['name'] for g in groups}
            folder = work / f'batches.{arch}'
            for old in [*folder.glob('[0-9]*'), *folder.glob('c[0-9]*')]:
                if old.name not in names: shutil.rmtree(old)
            pieces, pending = [None] * total, {}
            with concurrent.futures.ThreadPoolExecutor(width) as pool:
                while True:
                    op, *reply = receive()
                    if op == 'merge': break
                    if op != 'jobs': raise ValueError('Unexpected Metal scheduling request')
                    for i, state in reply[0]:
                        pending[pool.submit(one, i, state)] = i
                    done, _ = concurrent.futures.wait(pending, return_when=concurrent.futures.FIRST_COMPLETED)
                    if any(f.cancelled() or f.exception() is not None for f in done):
                        stopped.set()
                        # Drain in submission order. A cancelled earlier batch
                        # must never mask a compiler failure in another worker.
                        cancelled = None
                        for f in pending:
                            try: f.result()
                            except concurrent.futures.CancelledError as e: cancelled = cancelled or e
                        raise cancelled
                    reports = []
                    for f in done:
                        pieces[pending.pop(f)], report = f.result()
                        reports.append(report)
                    send(reports)
            counts, fb, fc, sparse = reply
            failed = list(map(tuple, fb)), list(map(tuple, fc))
            if sparse_fallbacks is not None: sparse_fallbacks.update((k, tuple(v)) for k, v in sparse)
            chunks = parts_of(pieces, counts, part_pipelines)
            send(list(map(len, chunks)))
            op, indices = receive()
            if op != 'done' or proc.wait(): raise ValueError('Incomplete Metal build result')
            chunk_items = [([bases[i] for i in b], [computes[i] for i in c]) for b, c in indices]
        finally:
            if proc.poll() is None: proc.kill()
"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "    return max(1, min(c // 3, m // (6 << 30)))",
            "\n",
            "    return _feo_pso('pso-build', dict(op='workers', cpus=max(0, c), memory=max(0, m)))",
        ),
        ("    st = os.stat(image)\n    here =", "def outputs(", QUICK),
        (
            "def failed_needs_sparse_retry(",
            "def write_failed(",
            r#"def _feo_current(work, arch, key, *, piece=False):
    return _feo_pso('pso-build', dict(op='current', work=str(work), arch=arch, key=key,
                                     tag=SPARSE_FALLBACK_TAG, piece=piece))


"#,
        ),
        (
            "    if dst.is_file() and dst.stat().st_size and kf.is_file()",
            "        return dst, True",
            "    if kf.is_file() and _feo_current(work, arch, key, piece=True):\n",
        ),
        (
            "        current = kf.is_file()",
            "        if files and current:",
            "        current = kf.is_file() and _feo_current(work, arch, key + _FEO_INDEX)\n",
        ),
        (
            "def groups_of(",
            "def part_name(",
            r#"def groups_of(bases, computes, batch_size, compute_size=COMPUTE_BATCH):
    groups = _feo_pso('pso-build', dict(op='groups', counts=[len(bases), len(computes)], sizes=[batch_size, compute_size]))
    return [(g['name'], bases[g['first']:g['end']] if g['render'] else [],
             [] if g['render'] else computes[g['first']:g['end']]) for g in groups]


"#,
        ),
        (
            "    groups = groups_of(bases, computes, batch_size, compute_size);",
            "        bdir = work / f'batches.{arch}' / name",
            START,
        ),
        (
            "        with fb_lock:\n            sparse_fb_all.update(sfb)",
            "    outs = [part] if len(chunks) == 1",
            FINISH,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal build marker {start}"
        );
        let at = script.find(start).context("Missing Metal build marker")?;
        let stop = at
            + script[at..]
                .find(end)
                .with_context(|| format!("Missing Metal build boundary {end}"))?;
        ensure!(stop > at, "Invalid Metal build boundary");
        script.replace_range(at..stop, body);
    }
    Ok(())
}
