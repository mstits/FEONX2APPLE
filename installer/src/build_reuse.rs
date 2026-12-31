//! Keep the driver's profile API and human-readable diagnostics. Rust decides
//! module eligibility and classifies both complete and partial match reports.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "def build_mismatch(",
            "\n\n",
            r#"def _build_reuse(op, **fields):
    try:
        proc = subprocess.run([_FEO_PACK, 'build-reuse'], input=json.dumps(dict(op=op, **fields)),
                              capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if proc.returncode: raise BuildError(proc.stderr.strip().removeprefix('Error: ') or 'Module comparison failed')
    try: return json.loads(proc.stdout)
    except ValueError as e: raise BuildError('Invalid module comparison') from e


def build_mismatch(d, name, g, *, batch=False):
    rows = g.builds()
    targets = ((d[v], v) for v in name) if batch else [(d, name)]
    return _build_reuse('check', batch=batch, selections=[
        dict(root=str(root), version=v, row=list(rows[v].items()) if v in rows else None) for root, v in targets])"#,
        ),
        (
            "    bad = [] if derived else [f'{v}: {x}' for v in versions for x in build_mismatch(",
            "\n",
            "    bad = [] if derived else build_mismatch(dirs, versions, g, batch=True)",
        ),
        (
            "def report_fix_coverage(",
            "            say(f'{m}: SDK-wide patches'",
            r#"def report_fix_coverage(patched, mods, reg):
    _show_build_fixes(_build_reuse('coverage', patched=str(patched), modules=list(mods)), reg)


def _show_build_fixes(reports, reg):
    for row in reports:
        m, lost = row['name'], row['registered']
        applied, absent = row['sdk_applied'], row['sdk_absent']
        if applied or absent:
"#,
        ),
        (
            "        if not tried:\n            if known and not any(",
            "        if missing: say(f'[RED] {m}: function patches",
            r#"        if row['uncovered']:
            say(f"[RED] {m}: no function patch carries the registered builds' fixes to this build ({lost}), and the game may stop where they were needed; see {reg.dir / 'README.md'}")
        missing = row['missing']
"#,
        ),
        (
            "        if len(missing) < len(tried):",
            "\n\n",
            r#"        if row['applied']: say(f'{m}: function patches applied: ' + ', '.join(map(repr, row['applied'])))"#,
        ),
        (
            "def build_modules_match(",
            "\n\n",
            r#"def build_modules_match(got, want, modules):
    return _build_reuse('matches', got=list(got.items()), want=list(want.items()), modules=list(modules))"#,
        ),
        (
            "        known = {(m, b) for row in builds.values()",
            "            say(f'this {artifact} uses the registered",
            r#"        kind, matches, registered_builds, other, reports = _build_reuse(
            'profile', got=list(packed.items()), builds=[(v, list(row.items())) for v, row in builds.items()],
            modules=list(modules), version=pkg_ver, same_title=g.title_id == reg.title_id,
            patched=str(patched) if patched else None)
        if kind == 'registered':
"#,
        ),
        (
            "        elif pkg_ver in matches:",
            "\n",
            "        elif kind == 'alias':",
        ),
        (
            "        elif matches:\n            title = f' under title ID",
            "\n            say(",
            r#"        elif kind == 'retagged':
            title = f' under title ID {g.title_id:016X}' if g.title_id != reg.title_id else ''"#,
        ),
        (
            "        if other and patched: report_fix_coverage(",
            "\n",
            "        _show_build_fixes(reports, reg)",
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected profile hook {start}"
        );
        let begin = driver.find(start).unwrap();
        let next = begin
            + driver[begin..]
                .find(end)
                .context("Missing profile report boundary")?;
        driver.replace_range(begin..next, replacement);
    }
    Ok(())
}
