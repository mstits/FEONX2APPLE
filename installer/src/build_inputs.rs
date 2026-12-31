//! The driver keeps live profiles and NUP package objects. Read only the
//! small metadata fields needed to select a build or report an A32 version.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "def build_id(nso):",
            "def _gone(",
            r#"def _feo_build_inputs(mode, data):
    try:
        p = subprocess.run([_FEO_PACK, 'build-inputs', mode], input=json.dumps(data),
                           capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if p.returncode: raise BuildError(p.stderr.strip().removeprefix('Error: ') or 'Cannot read build inputs')
    try: return json.loads(p.stdout)
    except ValueError as e: raise BuildError('Invalid build input result') from e


def build_id(nso):
    try: return _feo_pack('build-inputs', 'id', nso)
    except BuildError as e: raise OSError(str(e)) from e


"#,
        ),
        (
            "    for v, upd in targets:\n        PROG.set(step=f'main of ",
            "            tmp = work / 'exefs.partial';",
            r#"    # Read candidate headers together. A folder alias lookup must not
    # copy the entire ExeFS just to compare the identifier in main.
    candidates = None
    if fam.get('extracted') or fam.get('dump'):
        candidates = _feo_build_inputs('candidates', [bool(fam.get('extracted')),
                                       [str(upd or fam['base']) for _, upd in targets]])
    for index, (v, upd) in enumerate(targets):
        PROG.set(step=f'main of {"the base game" if upd is None else "update v" + str(v)}')
        if candidates is not None:
            bid, error = candidates[index]
            if error: raise BuildError(error)
        else:
"#,
        ),
        (
            "        bid = build_id(main) if main.exists() else None\n",
            "        if g:\n            ver = next(",
            r#"            bid = build_id(main) if main.exists() else None
        g = gamemod.by_build(bid, skip) if bid else None
        if candidates is None: rmtree(tmp)
"#,
        ),
        (
            "def code_modules(",
            "    if k.exefs == pack_nup.NO_DIR:",
            r#"def code_modules(fam, k, dst):
    if fam.get('dump'):
        _feo_pack('build-inputs', 'modules', k, dst)
        return
"#,
        ),
        (
            "def check_aarch64(",
            "def survey(",
            r#"def check_aarch64(exefs, what, hint=''):
    error = _feo_build_inputs('check', dict(versions=[('', str(exefs))], name=what, hint=hint))
    if error: raise Arm32Error(error)


def check_versions_aarch64(dirs, logs, g, name):
    if not dirs or getattr(g, 'get', lambda *_: '')('arch', '') == '32': return
    error = _feo_build_inputs('check', dict(versions=[(v, str(d / 'ExeFS')) for v, d in dirs.items()],
                              logs=str(logs), profile=g.id, name=name,
                              registered=[(v, b.get('display') or '') for v, b in g.builds().items()]))
    if error: raise Arm32Error(error)


"#,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected build input hook {start}"
        );
        let from = driver.find(start).unwrap();
        let to = from
            + driver[from..]
                .find(end)
                .context("Missing build input boundary")?;
        driver.replace_range(from..to, replacement);
    }
    Ok(())
}
