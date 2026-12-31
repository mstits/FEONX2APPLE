//! Send the whole prewarm export through one planner. Keep Metal compilation
//! and cache publication in the driver's existing failure and cleanup scope.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"def _feo_jobs(maps, entries, archs, platform, osmin, toolchain, size=0, out=None, pw=None):
    libs, lfns, sfns = maps
    plan = dict(libs=libs, lfns=lfns, sfns=sfns, entries=entries, fields=PIPELINE_FN_FIELDS,
                size=size, out=str(out) if out is not None else None, pw=str(pw) if pw is not None else None)
    return _feo_pso('metal-jobs', dict(plan=plan, archs=archs, platform=platform, os_min=osmin, toolchain=toolchain))


def _feo_job_config(maps, batch, labels):
    # Reuse the exported descriptor objects in their original order. Only the
    # ordered dependencies and indices crossed back from the Rust planner.
    libs, lfns, sfns = maps
    fds = {'library_function_descriptors': [lfns[k] for k in labels['lfns']]}
    if labels['sfns']: fds['specialized_function_descriptors'] = [sfns[k] for k in labels['sfns']]
    pd = {}
    for e in batch: pd.setdefault(e['kind'], []).append(e['desc'])
    return {'libraries': [dict(libs[k]) for k in labels['libs']], 'function_descriptors': fds, 'pipeline_descriptors': pd}


def prewarm_batch_script(libs_by_label, lfns_by_label, sfns_by_label, entries):
    maps, entries = (libs_by_label, lfns_by_label, sfns_by_label), list(entries)
    jobs = _feo_jobs(maps, entries, [''], '', '', '')
    return _feo_job_config(maps, entries, jobs[0]['labels'] if jobs else dict(libs=[], lfns=[], sfns=[]))


def prewarm_batch_key(config, arch, platform, osmin, toolchain):
    labels = [lib['label'].upper() for lib in config['libraries']]
    canon = dict(config, libraries=[dict(label=k, path=k + '.metallib') for k in labels])
    return _feo_pso('metal-jobs', dict(config=canon, archs=[arch], platform=platform, os_min=osmin, toolchain=toolchain))


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        ("def prewarm_batch_script(", "def prewarm_maps(", BRIDGE),
        (
            "def prewarm_complete_archive(",
            "def compile_prewarm_batch(",
            r#"def prewarm_batches(entries, size, out, archs, pw, maps, target):
    _, platform, osmin, toolchain = target or ('', '', '', '')
    jobs = _feo_jobs(maps, entries, archs, platform, osmin, toolchain, size, out, pw)
    return [([entries[i] for i in job['rows']],
             (job['keys'][0], bytes.fromhex(job['members'])) if job['labels'] is None else None)
            for job in jobs]


"#,
        ),
        (
            "    target = (archs[0], platform, osmin, toolchain)",
            "    doc = json.loads((export_dir",
            "",
        ),
        (
            "    size = batch_size or len(entries)",
            "        arch_dir = pw / arch;",
            r#"    try: jobs = _feo_jobs(maps, entries, archs, platform, osmin, toolchain, batch_size, out, pw)
    except ValueError as e: raise PrewarmFailed(str(e)) from e
    total = len(jobs)
    files, failed, publish = {}, [], {}
    for ai, arch in enumerate(archs):
"#,
        ),
        (
            "        for bi, ((batch, subset), cfg)",
            "            stem = bkey[:24];",
            r#"        for bi, job in enumerate(jobs, 1):
            batch = [entries[i] for i in job['rows']]
            subset, bkey = job['labels'] is None, job['keys'][ai]
"#,
        ),
        (
            "                    omitted = compile_prewarm_batch(cfg,",
            "                except PrewarmFailed as e:",
            r#"                    cfg = _feo_job_config(maps, batch, job['labels'])
                    omitted = compile_prewarm_batch(cfg, batch, cache, bwork, arch, platform, osmin, lib_dir, sparse_out=sparse_fb)
"#,
        ),
        (
            "            if subset:\n                write_bytes_changed(members,",
            "            if omitted or sparse_fb:",
            r#"            record = job['members']
            if omitted or sparse_fb or record is None: members.unlink(missing_ok=True)
            elif record: write_bytes_changed(members, bytes.fromhex(record))
"#,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected prewarm planner marker {start}"
        );
        let a = script.find(start).context("Missing Metal job marker")?;
        let b = a + script[a..]
            .find(end)
            .with_context(|| format!("Missing Metal job boundary {end}"))?;
        script.replace_range(a..b, body);
    }
    Ok(())
}
