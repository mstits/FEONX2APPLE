// SPDX-License-Identifier: MIT
//! The pinned caller leases scratch space and owns all subprocess callbacks.
//! Rust builds the retry scripts and controls each merge in publication order.
use anyhow::{Context, Result, ensure};

const COMPILE: &str = r#"def _feo_compiler(request, callback):
    with subprocess.Popen([_FEO_PACK, 'pso-compiler'], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        def send(value):
            proc.stdin.write(json.dumps(value, separators=(',', ':')).encode() + b'\n')
            proc.stdin.flush()
        try:
            send(request)
            for line in proc.stdout:
                op, *args = json.loads(line)
                if op == 'done':
                    if proc.wait() == 0: return args
                    break
                if op == 'failed': sys.exit(args[0])
                send(_say(*args) if op == 'say' else callback(op, *args))
            raise ValueError('Incomplete Metal compiler session')
        finally:
            if proc.poll() is None: proc.kill()


def compile_isolating(lib_dir, bases, computes, js, part, work, arch, platform, osmin, known_bad=None, ever_clean=None, sparse_fallbacks=None, sparse_bad_fns=None):
    cmap = host_constants(platform, osmin)
    iso = Path(work) / f'isolate.{arch}'
    shutil.rmtree(iso, ignore_errors=True)
    pieces = []
    def execute(op, *args):
        if op == 'trial':
            try: compile_archive(js, part, work, arch, platform, osmin, *args)
            except CompileFailed as e: return str(e)
        elif op == 'save':
            iso.mkdir(parents=True, exist_ok=True)
            pieces.append(iso / args[0])
            os.replace(part, pieces[-1])
        elif op == 'merge': pack_pieces(pieces, part, work, arch, platform)
        elif op == 'clean':
            if known_bad is not None: known_bad.difference_update(map(tuple, args[0]))
            if ever_clean is not None: ever_clean.update(map(tuple, args[0]))
        elif op == 'bad':
            if known_bad is not None: known_bad.update(map(tuple, args[0]))
        elif op == 'sparse':
            if sparse_bad_fns is not None: sparse_bad_fns.update(map(tuple, args[0]))
        else: raise ValueError('Unexpected Metal compiler callback')
    try:
        real = real_libraries(lib_dir, bases, work, computes)
        script = dict(root=str(Path(real).resolve()), path=str(js), **_feo_script_fields(bases, computes, cmap, None))
        failed, sparse = _feo_compiler(dict(op='compile', arch=arch, script=script,
            known=list(known_bad or ()), clean=None if ever_clean is None else list(ever_clean),
            sparse=list(sparse_bad_fns or ()), limits=_fail_limits(len(bases) + len(computes)),
            can_recover=cmap.get('dm_sparse_off') == (abi.SPARSE_OFF_FC, True)), execute)
    except IsolateFailed as e: sys.exit(str(e))
    finally:
        shutil.rmtree(iso, ignore_errors=True)
        clear_real_libraries(work)
    n = len(bases)
    if sparse_fallbacks is not None:
        sparse_fallbacks.update(('b', bases[i]) if i < n else ('c', computes[i-n]) for i in sparse)
    return [bases[i] for i in failed if i < n], [computes[i-n] for i in failed if i >= n]


"#;

const MERGE: &str = r#"    outs, lease = [], None
    def execute(op, *args):
        nonlocal lease
        if op == 'begin':
            outs.extend(map(Path, args[0]))
            for dst in outs: dst.unlink(missing_ok=True)
        elif op == 'free': return vol_space.free_bytes(work)
        elif op == 'scratch':
            lease = scratch.sub(*args) if scratch else None
            if lease is not None: return str(lease)
        elif op == 'pack':
            cmd, path, tmp = args
            with Path(path).open('a') as log:
                return subprocess.run(cmd, stdout=log, stderr=subprocess.STDOUT, env=dict(os.environ, TMPDIR=tmp)).returncode
        elif op == 'release':
            shutil.rmtree(lease, ignore_errors=True)
            lease = None
        else: raise ValueError('Unexpected Metal merge callback')
    try:
        _feo_compiler(dict(op='merge', arch=arch, sdk=sdk(platform), work=str(work), part=str(part),
            chunks=[list(map(str, chunk)) for chunk in chunks], maximum=ARCHIVE_MAX_BYTES,
            objects=PART_OBJECT_BYTES, bytes=PART_BYTES, pipelines=part_pipelines or PART_PIPELINES), execute)
    except BaseException:
        for dst in outs: dst.unlink(missing_ok=True)
        raise
    finally:
        if lease is not None: shutil.rmtree(lease, ignore_errors=True)
"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        ("def _record_batch_outcome(", "def pack_pieces(", ""),
        ("def _item_fns(", "class IsolateFailed(", COMPILE),
        (
            "    outs = [part] if len(chunks) == 1",
            "    return (*failed, outs, chunk_items)",
            MERGE,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal compiler marker {start}"
        );
        let at = script
            .find(start)
            .context("Missing Metal compiler marker")?;
        let stop = at
            + script[at..]
                .find(end)
                .with_context(|| format!("Missing Metal compiler boundary {end}"))?;
        ensure!(stop > at, "Empty Metal compiler boundary");
        script.replace_range(at..stop, body);
    }
    Ok(())
}
