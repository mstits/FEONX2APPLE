// SPDX-License-Identifier: MIT
//! Install after the export and records bridges. The Rust planner feeds the
//! schedule directly to the records worker. Only cache misses need callbacks
//! with references into the host's original, insertion-ordered descriptors.
use anyhow::{Context, Result, ensure};

const EXPORT: &str = r#"    if getattr(_record_worker, 'prebuild', None) is not None:
        ok, value = _record('dispatch', prebuild=True, request=dict(op=op, **args))
        if not ok: raise PrewarmFailed(value)
        return value
    try: return _feo_pso('pso-export', dict(op=op, **args))
"#;

const SESSION: &str = r#"def _record_session(prebuild=False):
    command, name = ('pso-prebuild', 'prebuild') if prebuild else ('pso-records', 'proc')
    with subprocess.Popen([_FEO_PACK, command], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        previous = getattr(_record_worker, name, None)
        setattr(_record_worker, name, proc)
        try:
            yield
            proc.stdin.close()
            if proc.wait(): raise PrewarmFailed('Error writing Metal prewarm records')
        finally:
            setattr(_record_worker, name, previous)
            if proc.poll() is None: proc.kill()


def _record(op, *, prebuild=False, **args):
    payload = dict(op=op, **args)
    proc = getattr(_record_worker, 'prebuild' if prebuild else 'proc', None)
    if proc is None: return _feo_pso('pso-records', payload)
    proc.stdin.write(json.dumps(payload, separators=(',', ':')).encode() + b'\n')
    proc.stdin.flush()
    return _record_reply(proc)


def _record_reply(proc):
    line = proc.stdout.readline()
    if not line: raise PrewarmFailed('Incomplete Metal prewarm records')
    return json.loads(line)


"#;

const COMPILE: &str = r#"    doc = json.loads((export_dir / 'prewarm_export.json').read_bytes())
    plan = dict(doc=doc, fields=PIPELINE_FN_FIELDS, size=batch_size, out=str(out), pw=str(pw),
                export=str(export_dir), trim=trim_state(platform), maximum=ARCHIVE_MAX_BYTES)
    request = dict(schedule=plan, archs=archs, platform=platform, os_min=osmin, toolchain=toolchain)
    try: data = json.dumps(request, separators=(',', ':'), allow_nan=False, sort_keys=True).encode()
    except ValueError as e: raise PrewarmFailed(str(e)) from e
    records = _record_worker.proc
    with subprocess.Popen([_FEO_PACK, 'metal-jobs'], stdin=subprocess.PIPE, stdout=records.stdin,
                          stderr=subprocess.PIPE) as planner:
        _, error = planner.communicate(data)
    del data
    if planner.returncode:
        raise PrewarmFailed(error.decode('utf-8', 'replace').strip().removeprefix('Error: ') or 'metal-jobs failed')
    answer = _record_reply(records)
    while True:
        op, messages, *reply = answer
        for line in messages: print(line, flush=True)
        if op == 'error': raise PrewarmFailed(reply[0])
        if op == 'done':
            files, failed = reply
            return {a: list(map(Path, group)) for a, group in files}, list(map(tuple, failed))
        if op != 'compile': raise PrewarmFailed('Invalid prewarm compiler action')
        arch, path, folder, name, job, groups = reply
        entries, fds, sparse = doc['pipelines'], doc.get('function_descriptors', {}), set()
        batch = [entries[i] for i in job['rows']]
        functions = {'library_function_descriptors': [fds['library_function_descriptors'][i] for i in job['functions']]}
        if job['specialized']:
            functions['specialized_function_descriptors'] = [fds['specialized_function_descriptors'][i] for i in job['specialized']]
        cfg = dict(libraries=[dict(doc['libraries'][i]) for i in job['libraries']], function_descriptors=functions,
                   pipeline_descriptors={k: [entries[i]['desc'] for i in indices] for k, indices in groups})
        try:
            lease = scratch.sub(name, space_needed(len(batch))) if scratch else None
            omitted = compile_prewarm_batch(cfg, batch, Path(path), lease or Path(folder), arch,
                                            platform, osmin, lib_dir, sparse_out=sparse)
            outcome = dict(omitted=omitted, sparse=list(sparse))
        except PrewarmFailed as e:
            outcome = dict(omitted=[], sparse=[], error=str(e))
        answer = _record('compiled', outcome=outcome)


"#;

const UPDATE: &str = r#"@_record_session(prebuild=True)
def update_prewarm(a, lib_dir, out, work, archs, zero, scratch=None, *, rows=None):
    if rows is None: rows = prewarm_rows(a.manifest) if a.prewarm_host else ''
    answer = _record('update', prebuild=True, host=str(a.prewarm_host) if a.prewarm_host else None,
                     has_rows=bool(rows), count=rows.count('\n'))
    while True:
        op, message, *args = answer
        if message: print(message, flush=True)
        if op == 'done': return args[0]
        if op == 'clear':
            clear_prewarm(out)
            answer = _record('cleared', prebuild=True)
            continue
        try:
            if op == 'export':
                osmin = a.os_min or os_min_default(a.platform)
                export_dir, reused = prewarm_export(a.prewarm_host, lib_dir, a.shader_map[0] if a.shader_map else '',
                    rows, work, zero, mwa_on(a.platform, osmin), rop_f16=rop_f16_for(a.platform))
                answer = _record('exported', prebuild=True, reused=reused)
            elif op == 'compile':
                files, omitted = prewarm_compile(export_dir, out, archs, a.platform, osmin, tool_version(a.platform),
                                                  work, lib_dir, a.batch_size, scratch=scratch)
                answer = _record('compiled', prebuild=True, omitted=omitted,
                                 sizes=[f.stat().st_size for group in files.values() for f in group])
            else: raise ValueError('Invalid Metal prebuild action')
        except (PrewarmFailed, OSError) as e:
            answer = _record('failed', prebuild=True, reason=str(e))


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "    try: return _feo_pso('pso-export',",
            "    except ValueError as e: raise PrewarmFailed(str(e)) from e",
            EXPORT,
        ),
        ("def _record_session():", "def prewarm_positions(", SESSION),
        (
            "    doc = json.loads((export_dir / 'prewarm_export.json').read_bytes())",
            "def publish_prewarm(",
            COMPILE,
        ),
        ("def update_prewarm(", "def save_run(", UPDATE),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal prebuild marker {start}"
        );
        let begin = script
            .find(start)
            .context("Missing Metal prebuild marker")?;
        let stop = begin
            + script[begin..]
                .find(end)
                .with_context(|| format!("Missing Metal prebuild boundary {end}"))?;
        ensure!(stop > begin, "Empty Metal prebuild section");
        script.replace_range(begin..stop, body);
    }
    Ok(())
}
