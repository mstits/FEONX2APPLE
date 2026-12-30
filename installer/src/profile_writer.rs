//! Keep the survey and the shared shader table templates in the driver.
//! Only pass the facts the macOS profile uses, excluding imports and exports.
use anyhow::{Context, Result};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, body) in [
        ("def ipa_name(", "EMPTY_TABLES = ", ""),
        (
            "def write_profile(",
            "# ---- Derived profile",
            r#"def write_profile(pdir, app, f, program_of=None):
    # Avoid guessing again for a hand-edited profile. The packer rechecks the
    # file under its directory lock even when it receives a reuse request.
    request = None
    if not os.path.lexists(pdir / 'game.tsv'):
        F = f['F']
        R = F['romfs']
        request = dict(app=app, program=F['program'], program_of=program_of,
                       name=f['name'], sdk=str(F['sdk']) if F['sdk'] is not None else '?',
                       survey=str(f['survey']), version=f['version'], display=f['display'],
                       guesses=pg.guess(F), bids={m: v.get('bid') for m, v in F['mods'].items()},
                       dirs=[d for d, _ in R['dirs'].most_common(24)], marker=R['biggest'][1],
                       tables=EMPTY_TABLES)
    try:
        proc = subprocess.run([_FEO_PACK, 'write-profile', pdir], input=json.dumps(request),
                              capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if proc.returncode: raise BuildError(proc.stderr.strip().removeprefix('Error: ') or 'Profile generation failed')
    for line in proc.stdout.splitlines(): say(line)


"#,
        ),
    ] {
        let begin = driver
            .find(start)
            .context("Missing provisional profile helper")?;
        let stop = begin
            + driver[begin..]
                .find(end)
                .context("Missing profile boundary")?;
        driver.replace_range(begin..stop, body);
    }
    Ok(())
}
