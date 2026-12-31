use anyhow::{Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (from, to) in [
        (
            "import layer_tool_files, missing_rewrite_outputs, python_tool_files, rewrite_outputs_complete, rewriter_tool_files",
            "import layer_tool_files, python_tool_files, rewriter_tool_files",
        ),
        (
            "def rewrite(py, repo, exe_dir,",
            r#"def _feo_rewrite_plan(dst, names, manifest, arm32=False, workers=None):
    data = dict(folder=str(dst), names=list(names), manifest=manifest, arm32=arm32,
                cores=os.cpu_count() or 4, workers=workers)
    try:
        child = subprocess.run([_FEO_PACK, 'rewrite-plan'], input=json.dumps(data),
                               text=True, capture_output=True)
    except OSError as e: raise BuildError(str(e)) from e
    if child.returncode: raise BuildError(child.stderr.strip().removeprefix('Error: '))
    return json.loads(child.stdout)


def missing_rewrite_outputs(dst, names, has_nro, *, arm32=False):
    return _feo_rewrite_plan(dst, names, has_nro, arm32)[2]


def rewrite(py, repo, exe_dir,"#,
        ),
        (
            "        if rewrite_outputs_complete(out, names, False, arm32=True) and",
            "        cores, _, missing = _feo_rewrite_plan(out, names, False, True)\n        if not missing and",
        ),
        (
            "        cores = max(2, os.cpu_count() or 4)\n        try:\n            proc_group.run_parallel(",
            "        try:\n            proc_group.run_parallel(",
        ),
        (
            "    if rewrite_outputs_complete(out, names, manifest.is_file()) and",
            "    cores, jobs, missing = _feo_rewrite_plan(out, names, manifest.is_file(), workers=workers)\n    if not missing and",
        ),
        (
            "    cores = max(2, os.cpu_count() or 4)\n    jobs = max(1, min(cores, 2 * cores // max(1, len(names))))   # patch_nso.py workers per module, so parallel rewrites don't oversubscribe\n    rewrite_env = dict(env, DM_REWRITE_J=str(workers if workers is not None else jobs))",
            "    rewrite_env = dict(env, DM_REWRITE_J=str(jobs))",
        ),
    ] {
        ensure!(
            driver.matches(from).count() == 1,
            "Unexpected rewrite driver boundary {from}"
        );
        *driver = driver.replacen(from, to, 1);
    }
    Ok(())
}
