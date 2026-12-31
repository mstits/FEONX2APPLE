// SPDX-License-Identifier: MIT
//! Keep the pinned resolver, compiler entry points and scratch leases. A
//! single Rust command writes every retry and selects the pieces to merge.
use anyhow::{Context, Result, ensure};

const SCRIPT: &str = r#"def _feo_sparse():
    return dict(fields=PIPELINE_FN_FIELDS, sparse_id=abi.SPARSE_OFF_FC)


def _prewarm_sparse_fallback(config, desc):
    request = dict(config=config, desc=desc, sparse=_feo_sparse())
    result, = _feo_compiler(dict(sparse=request), None, ('pso-warm',))
    return tuple(result) if result else None


def _script_with_extra_sfns(config, extra_sfns, pd):
    request = dict(config=config, extra=list(extra_sfns), pd=pd)
    result, = _feo_compiler(dict(extra=request), None, ('pso-warm',))
    return result


def _feo_warm(config, dst, work, arch, platform, osmin, size=0, entries=None, lib_dir=None, sparse_out=None):
    work = Path(work)
    started = False
    def execute(op, *args):
        nonlocal started
        if op == 'prepare':
            shutil.rmtree(work, ignore_errors=True)
            work.mkdir(parents=True)
            started = True
        elif op == 'resolve':
            js = Path(args[0])
            script_libraries([js], lib_dir, work / 'libraries')
            return json.loads(js.read_text())
        elif op == 'trial':
            try: compile_archive(*map(Path, args[:3]), arch, platform, osmin, args[3])
            except CompileFailed as e: return str(e)
        elif op == 'sparse':
            if sparse_out is not None: sparse_out.add(tuple(args))
        elif op == 'merge':
            pieces, part, folder = args
            pack_pieces(list(map(Path, pieces)), Path(part), Path(folder), arch, platform)
        elif op == 'pack':
            with Path(args[1]).open('w') as log:
                return subprocess.run(args[0], stdout=log, stderr=subprocess.STDOUT, env=dict(os.environ, TMPDIR=str(work))).returncode
        else: raise ValueError('Unexpected Metal prewarm callback')
    plan = dict(arch=arch, sdk=sdk(platform), work=str(work), dst=str(dst), max_failed=MAX_FAILED,
                sparse=_feo_sparse(), kinds=PIPELINE_KINDS, size=size, entries=entries, config=config)
    try:
        staged, omitted = _feo_compiler(dict(compile=plan), execute, ('pso-warm',))
    except (PrewarmFailed, IsolateFailed) as e:
        if started: shutil.rmtree(work, ignore_errors=True)
        if isinstance(e, IsolateFailed): raise PrewarmFailed(str(e)[-2000:]) from e
        raise
    except BaseException:
        if started and entries is None:
            for iso in work.glob('*/iso'): shutil.rmtree(iso, ignore_errors=True)
        raise
    if entries is not None:
        publish(Path(staged), dst)
        return list(map(tuple, omitted))
    os.replace(staged, dst)
    shutil.rmtree(work, ignore_errors=True)
    return [(kind, config['pipeline_descriptors'][kind][pos], why) for pos, kind, why in omitted]


def compile_script(config, dst, work, arch, platform, osmin, batch_size):
    return _feo_warm(config, dst, work, arch, platform, osmin, batch_size or 0)


"#;

const BATCH: &str = r#"def compile_prewarm_batch(config, entries, dst, work, arch, platform, osmin, lib_dir, sparse_out=None):
    try:
        return _feo_warm(config, dst, work, arch, platform, osmin, entries=list(entries), lib_dir=lib_dir, sparse_out=sparse_out)
    except (LookupError, OSError, ValueError) as e:
        raise PrewarmFailed(str(e)) from e
    finally:
        shutil.rmtree(work, ignore_errors=True)


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "                if op == 'failed': sys.exit(args[0])",
            "                send(_say",
            r#"                if op == 'failed':
                    if command == ('pso-warm',): raise PrewarmFailed(args[0])
                    sys.exit(args[0])
"#,
        ),
        (
            "def _prewarm_sparse_fallback(",
            "_record_worker = threading.local()",
            SCRIPT,
        ),
        ("def compile_prewarm_batch(", "@_record_session()", BATCH),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal prewarm marker {start}"
        );
        let at = script.find(start).context("Missing Metal prewarm marker")?;
        let stop = at
            + script[at..]
                .find(end)
                .with_context(|| format!("Missing Metal prewarm boundary {end}"))?;
        script.replace_range(at..stop, body);
    }
    Ok(())
}
