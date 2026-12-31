// SPDX-License-Identifier: MIT
//! Install after pso_build and pso_compiler. The pinned driver retains its
//! callback API for descriptor generation, scratch leasing and metal-tt.
use anyhow::{Context, Result, ensure};

const READ: &str = r#"def _feo_worker(work, arch, op, **args):
    return _feo_pso('pso-worker', dict(cache=dict(work=str(work), arch=arch), action=dict(op=op, **args)))


def read_failed(work, arch):
    bases, kernels = _feo_worker(work, arch, 'read_failed')
    return list(map(tuple, bases)), list(map(tuple, kernels))


"#;

const WRITE: &str = r#"def write_failed(work, arch, bases, computes):
    _feo_worker(work, arch, 'write_failed', tag=SPARSE_FALLBACK_TAG, failed=[bases, computes])


def read_sparse_fallback(work, arch):
    return {(kind, tuple(row)) for kind, row in _feo_worker(work, arch, 'read_sparse')}


def write_sparse_fallback(work, arch, items):
    _feo_worker(work, arch, 'write_sparse', sparse=list(items))


"#;

const COMPILE: &str = r#"    lease = None
    def execute(op, *args):
        nonlocal lease
        if op == 'key':
            cfg = script(lib_dir, bases, computes, host_constants(platform, osmin))
            libraries = library_digest(lib_dir, bases, computes, digests=digests)
            return archive_key(cfg, libraries, arch, platform, osmin, toolchain)
        if op == 'scratch':
            lease = scratch.sub(*args) if scratch else None
            return str(lease) if lease is not None else None
        if op == 'compile':
            sparse = set()
            failed = compile_isolating(lib_dir, bases, computes, *map(Path, args), arch, platform, osmin,
                known_bad=known_bad, ever_clean=ever_clean, sparse_fallbacks=sparse, sparse_bad_fns=sparse_bad_fns)
            return failed, list(sparse)
        raise ValueError('Unexpected Metal batch callback')
    try:
        request = dict(cache=dict(work=str(work), arch=arch), tag=SPARSE_FALLBACK_TAG, count=len(bases)+len(computes))
        path, reused = _feo_compiler(request, execute, ('pso-worker', 'compile'))
        return Path(path), reused
    finally:
        if lease is not None: shutil.rmtree(lease, ignore_errors=True)


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, stop, body) in [
        ("def read_failed(", "def _feo_current(", READ),
        ("def write_failed(", "def _base_fns(", WRITE),
        (
            "def _feo_compiler(request, callback):",
            "stdin=subprocess.PIPE",
            "def _feo_compiler(request, callback, command=('pso-compiler',)):\n    with subprocess.Popen([_FEO_PACK, *command], ",
        ),
        (
            "    \"\"\"Cache one bounded group",
            "def groups_of(",
            COMPILE,
        ),
        (
            "        fb, fc = read_failed(bdir, arch)",
            "    with subprocess.Popen([_FEO_PACK, 'pso-build', 'schedule']",
            "        return piece, (i, reused, list(sbf or ()))\n\n",
        ),
        (
            "            send(dict(bases=bases, computes=computes, sizes=",
            "            op, width, groups = receive()",
            "            send(dict(bases=bases, computes=computes, sizes=[batch_size, compute_size], workers=[base_jobs, jobs],\n                      cache=dict(work=str(work), arch=arch)))\n",
        ),
        (
            "            names = {g['name'] for g in groups}",
            "            pieces, pending = ",
            "",
        ),
        (
            "                    if op == 'merge': break",
            "                    if op != 'jobs':",
            "                    if op == 'merge': break\n                    if op == 'declarations':\n                        send(_feo_declarations(lib_dir, reply[0]))\n                        continue\n",
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal worker marker {start}"
        );
        let at = script.find(start).context("Missing Metal worker marker")?;
        let end = at
            + script[at..]
                .find(stop)
                .with_context(|| format!("Missing Metal worker boundary {stop}"))?;
        ensure!(end > at, "Empty Metal worker boundary");
        script.replace_range(at..end, body);
    }
    Ok(())
}
