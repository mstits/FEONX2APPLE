//! Keep live package objects and symbol readers in the driver. The report
//! consumes compact facts and reads its manifest and tool logs in place.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, stop, replacement) in [
        (
            "def _md_cell(",
            "def survey_extracted(",
            r#"def _header_rules(known, most):
    return dict(known=[m.hex() for m, _ in known], ignore=(*pg.GL_FILES, '.nro', '.nrr'), most=most)


def unknown_headers(files, most, known):
    # A failed shader split can include several images. Stream their rows
    # without making a list of every path or interleaving program mounts.
    try:
        with subprocess.Popen([_FEO_PACK, 'build-plan', 'headers'], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding='utf-8') as p:
            try:
                p.stdin.write(json.dumps(_header_rules(known, most)) + '\n')
                for path, size, head in files:
                    p.stdin.write(json.dumps((path.encode(errors='replace').decode(), size, head.hex())) + '\n')
                p.stdin.flush()
            except BrokenPipeError: pass
            out, err = p.communicate()
    except OSError as e: raise BuildError(str(e)) from e
    if p.returncode: raise BuildError(err.strip().removeprefix('Error: ') or 'Header summary failed')
    try: return json.loads(out)
    except ValueError as e: raise BuildError('Invalid header summary') from e


"#,
        ),
        ("    R = [f'# Survey:", "    census = [ex / 'ExeFS'", ""),
        (
            "        R += (logs / f'census_",
            "    PROG.stage('survey: imports",
            "",
        ),
        (
            "    R += (logs / 'nso_syms.log')",
            "    G = pg.guess(F)",
            "",
        ),
        (
            "    vulkan, gl = S['graphics'][0]",
            "    for n in notes: say(n)",
            r#"    def counts(key, sizes, limit=None):
        return [(k, n, rom[sizes][k]) for k, n in rom[key].most_common(limit)]
    request = dict(app=app, title=title or '?', display=dv or '?',
                   base=package_size(fam, fam['base']) if fam['base'] is not None else None,
                   base_selected=upd is None, updates=[(str(v), package_size(fam, p), p is upd and v == vnum(version)) for v, p in fam['updates']],
                   dlc=[package_size(fam, p) for _, _, p in fam['dlc']],
                   modules=[(n, m['kind'], m['bid'], m['sizes'], m['bss']) for n, m in mods.items()],
                   program=F['program'], sysres=F['sysres'] if (ex / 'ExeFS/main.npdm').exists() else None,
                   sdk=list(F['sdkver']), components=list(F['comps']), unity=list(F['unity']), read=pg.UNITY_READ,
                   markers=list(F['markers'].items()), glslc=F['glslc'], nvn='nvnBootstrapLoader' in mods['main']['imports'],
                   files=rom['n'], size=rom['bytes'], top=counts('tops', 'topb', 20), magics=counts('mags', 'magb'),
                   extensions=rom['exts'].most_common(20), nro=rom['exts']['.nro'], nrr=rom['exts']['.nrr'], pak=rom['exts']['.pak'],
                   rules=_header_rules(pg.MAGICS, 15), shaders=S, added=list(nro_add), profile=list(G.items()))
    try:
        result = subprocess.run([_FEO_PACK, 'build-plan', 'survey', work], input=json.dumps(request),
                                capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if result.returncode: raise BuildError(result.stderr.strip().removeprefix('Error: ') or 'Survey report failed')
    try: notes = json.loads(result.stdout)
    except ValueError as e: raise BuildError('Invalid survey notes') from e
"#,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected survey hook {start}"
        );
        let from = script.find(start).context("Missing survey hook")?;
        let to = from
            + script[from..]
                .find(stop)
                .context("Missing survey boundary")?;
        script.replace_range(from..to, replacement);
    }
    Ok(())
}
