// SPDX-License-Identifier: MIT
//! Attach the exporter after the pinned compiler, library and records adapters.
//! The driver retains the host subprocess and lease callbacks. The records
//! worker owns the entire prewarm cache, including all GPU targets.
use anyhow::{Context, Result, ensure};

const EXPORT: &str = r#"def _feo_export(op, **args):
    try: return _feo_pso('pso-export', dict(op=op, **args))
    except ValueError as e: raise PrewarmFailed(str(e)) from e


def prewarm_tables(shader_map):
    return list(map(Path, _feo_export('tables', map=str(shader_map))))


def library_stamp(lib_dir):
    return _feo_export('stamp', lib=str(Path(str(lib_dir)).resolve())).encode()


def _feo_export_inputs(host, rows, lib_dir, zero, os_build, mwa, rop_f16):
    return dict(host=str(host), rows=rows, lib=str(Path(str(lib_dir)).resolve()), zero=bool(zero),
                os_build=os_build, mwa=bool(mwa), rop=rop_f16)


def prewarm_host_key(host, rows, tables, lib_dir, zero, os_build='', mwa=True, rop_f16=None):
    return _feo_export('key', inputs=_feo_export_inputs(host, rows, lib_dir, zero, os_build, mwa, rop_f16),
                       tables=list(map(str, tables)))


def prewarm_export(host, lib_dir, shader_map, rows, work, zero, mwa=True, rop_f16=None):
    host = Path(host).resolve()
    lib = shader_lib.view(Path(str(lib_dir)).resolve())
    pw = Path(work).resolve() / 'prewarm'
    prepared = _feo_export('prepare', pw=str(pw), map=str(shader_map),
                           inputs=_feo_export_inputs(host, rows, lib, zero, '', mwa, rop_f16))
    if prepared is None: return pw / 'export', True
    key, settings = prepared
    env = {k: v for k, v in os.environ.items() if not k.startswith(('DM_', 'MTL_')) or k == 'DM_PSO_PREBUILD_THREADS'}
    env.update(settings)
    try:
        with (pw / 'host.log').open('w') as log:
            status = subprocess.run([str(host)], stdout=log, stderr=subprocess.STDOUT, env=env, cwd=str(pw)).returncode
    except OSError as e:
        _feo_export('finish', pw=str(pw), key=key, status=None)
        raise PrewarmFailed(f'cannot run the prewarm host {host}: {e}') from e
    for message in _feo_export('finish', pw=str(pw), key=key, status=status):
        print('pso_offline: prewarm: ' + message, flush=True)
    return pw / 'export', False


"#;

const SCHEDULE: &str = r#"    def job_record(job):
        return dict(keys=job['keys'], members=job['members'], subset=job['labels'] is None,
                    rows=[(e['kind'], e.get('key'), e.get('sparse_fallback_key'))
                          for e in (entries[i] for i in job['rows'])])
    answer = _record('schedule', plan=dict(out=str(out), export=str(export_dir), pw=str(pw),
                     platform=platform, archs=archs, trim=trim_state(platform), maximum=ARCHIVE_MAX_BYTES,
                     jobs=[job_record(j) for j in jobs]))
    while True:
        op, messages, *reply = answer
        for line in messages: print(line, flush=True)
        if op == 'error': raise PrewarmFailed(reply[0])
        if op == 'done':
            files, failed = reply
            return {a: list(map(Path, group)) for a, group in files}, list(map(tuple, failed))
        if op != 'compile': raise PrewarmFailed('Invalid prewarm compiler action')
        arch, n, path = reply
        cache, job, sparse = Path(path), jobs[n], set()
        batch = [entries[i] for i in job['rows']]
        try:
            lease = scratch.sub(f'prewarm-{arch}-{cache.stem}', space_needed(len(batch))) if scratch else None
            cfg = _feo_job_config(maps, batch, job['labels'])
            omitted = compile_prewarm_batch(cfg, batch, cache, lease or cache.with_suffix('.work'), arch,
                                            platform, osmin, lib_dir, sparse_out=sparse)
            outcome = dict(omitted=omitted, sparse=list(sparse))
        except PrewarmFailed as e:
            outcome = dict(omitted=[], sparse=[], error=str(e))
        answer = _record('compiled', outcome=outcome)


def publish_prewarm(out, sources):
    _feo_export('publish', out=str(out), sources={name: str(src) for name, src in sources.items()})


def clear_prewarm(out):
    publish_prewarm(out, {})


"#;

const FINAL: &str = r#"    _feo_export('clean', out=str(out), names=[f.name for files in published.values() for f in files],
                gpus=gpus, stamp=st)
    prewarm = update_prewarm(a, lib_dir, out, work, gpus, zero, scratch=scratch, rows=warm)
    _feo_export('summary', out=str(out), archs=archs, platform=a.platform, osmin=osmin, toolchain=tv,
                bases=len(bases), computes=len(computes), rest=rest, failed_bases=failed_bases,
                failed_computes=failed_computes, published={k:len(v) for k,v in published.items()}, prewarm=prewarm)
"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        ("def prewarm_tables(", "def script_libraries(", EXPORT),
        (
            "    total = len(jobs)\n    files, failed, publish =",
            "def update_prewarm(",
            SCHEDULE,
        ),
        (
            "            text = (out / 'archive.tsv').read_text()",
            "        save_run(work,",
            "            _feo_export('refresh', out=str(out), prewarm=prewarm)\n",
        ),
        (
            "    keep = {f.name for files in published.values()",
            "    save_run(work,",
            FINAL,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal export marker {start}"
        );
        let a = script.find(start).context("Missing Metal export marker")?;
        let b = a + script[a..]
            .find(end)
            .with_context(|| format!("Missing Metal export boundary {end}"))?;
        ensure!(b > a, "Invalid Metal export boundary");
        script.replace_range(a..b, body);
    }
    Ok(())
}
