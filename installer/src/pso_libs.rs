// SPDX-License-Identifier: MIT
//! Marshal only library and function descriptors. Keep the original Python
//! documents so untouched pipeline fields keep their ordering and number text.
use anyhow::{Context, Result, ensure};

const DIRECT: &str = r#"def _feo_libraries(op, **options):
    result = _feo_pso('pso-libs', dict(op=op, **options))
    if 'missing' in result: raise LookupError(result['missing'])
    if 'absent' in result: raise FileNotFoundError(result['absent'])
    if 'errno' in result: raise OSError(result['errno'], os.strerror(result['errno']), result.get('path'))
    return result


def real_libraries(lib_dir, bases, work, computes=()):
    plan = dict(root=str(lib_dir), bases=list(bases), computes=list(computes))
    slow = os.path.isdir(lib_dir) and vol_space.fs_type(lib_dir) in vol_space.SLOW_SCRATCH_FS
    staged = _feo_libraries('batch', plan=plan, work=str(Path(work)), slow=slow)
    return Path(staged['real']) if staged['real'] is not None else lib_dir


"#;

const PREWARM: &str = r#"def script_libraries(scripts, lib_dir, real):
    data = {js: json.loads(Path(js).read_text()) for js in scripts}
    tables = [(d.get('libraries', []), d.get('function_descriptors', {})) for d in data.values()]
    paths = {lib.get('path', '') for libs, _ in tables for lib in libs}
    local = [p for p in paths if Path(p).is_file() and vol_space.fs_type(p) not in vol_space.SLOW_SCRATCH_FS]
    real = Path(real)
    shutil.rmtree(real, ignore_errors=True)
    edits = _feo_libraries('prewarm', root=str(lib_dir), real=str(real), local=local, scripts=tables)['edits']
    for (js, d), (libs, fds), edit in zip(data.items(), tables, edits, strict=True):
        for i, path in edit['paths']: libs[i]['path'] = path
        for label, path in edit['add']: libs.append(dict(label=label, path=path))
        for i, label in edit['refs']: fds['library_function_descriptors'][i]['library'] = label
        Path(js).write_text(json.dumps(d, indent=1))
    return real


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        ("def real_libraries(", "def clear_real_libraries(", DIRECT),
        (
            "def script_libraries(",
            "def _prewarm_sparse_fallback(",
            PREWARM,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal library marker {start}"
        );
        let from = script.find(start).context("Missing Metal library stage")?;
        let to = from
            + script[from..]
                .find(end)
                .context("Missing Metal library boundary")?;
        script.replace_range(from..to, body);
    }
    Ok(())
}
