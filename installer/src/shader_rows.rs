//! Move registered shader table reconciliation out of the Mac driver.
//! The Python caller still owns promotion and publication of a profile.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "def data_rows(b):",
            "def _mod_scan_has_unread(",
            r#"GLSLC_PLAY_SOURCE = '/glslc_play/'
MODS_SOURCE = '/mods/'


def _shader_rows_request(args, data):
    try:
        p = subprocess.run([_FEO_PACK, 'shader-rows', *args], input=data, capture_output=True)
    except OSError as e: raise BuildError(str(e)) from e
    if p.returncode: raise BuildError(p.stderr.decode(errors='replace').strip().removeprefix('Error: '))
    try:
        kind, rows = json.loads(p.stdout)
        if kind not in ('', 'dlc', 'compute') or not isinstance(rows, str): raise ValueError
    except (ValueError, TypeError) as e: raise BuildError('Invalid shader table response') from e
    return kind, rows


def _feo_shader_rows(g, tables, log='', dlc=False, compute=False, names=()):
    paths = [g.table(n) for n in tool_inputs.SPLIT_GENERATED_TABLES]
    args = ['check', '1' if dlc else '0', '1' if compute else '0', tables, *paths, *names]
    return _shader_rows_request(args, log.encode() if compute else b'')


def table_difference(name, profile, split):
    return _shader_rows_request(['difference', name, str(len(profile))], profile + split)[1]


def optional_shader_change(g, tables):
    return _feo_shader_rows(g, tables, dlc=True)[0] == 'dlc'


def compute_reader_additions(g, tables, split_log):
    return _feo_shader_rows(g, tables, split_log, compute=True)[0] == 'compute'


"#,
        ),
        (
            "        try: same = (tmp / 'pkg').is_dir() and (t / 'pso_pairs.tsv').is_file() and all(data_rows(",
            "        if not bad and same:",
            r#"        try: same = (tmp / 'pkg').is_dir() and (t / 'pso_pairs.tsv').is_file() and not _feo_shader_rows(g, t, names=check)[1]
        except (BuildError, OSError): same = False
"#,
        ),
        (
            "    if not write_tables and derive_dlc and optional_shader_change(",
            "    for n in SPLIT_SIDE_TABLES:",
            r#"    if not write_tables:
        check = names + tuple(n for n in SPLIT_SIDE_TABLES if g.table(n).is_file())
        kind, rows = _feo_shader_rows(g, tmp / 'tables', text, derive_dlc, derive_compute, check)
        if kind == 'dlc': promote(derive_dlc, kind)
        elif kind == 'compute': promote(derive_compute, kind)
"#,
        ),
        (
            "    else:\n        # Data rows byte-identical to the profile's",
            "raise BuildError(f'the split shader tables differ",
            "    elif rows:\n        ",
        ),
    ] {
        let mut hits = driver.match_indices(start);
        let (begin, _) = hits
            .next()
            .with_context(|| format!("Missing shader comparison {start}"))?;
        ensure!(hits.next().is_none(), "Ambiguous shader comparison {start}");
        let finish = begin
            + driver[begin..]
                .find(end)
                .context("Missing shader comparison boundary")?;
        driver.replace_range(begin..finish, replacement);
    }
    Ok(())
}
