//! Keep Python's live callbacks for compiler execution, progress and
//! PATH resolution. The Rust planner owns command order and diagnostics.
use anyhow::{Context, Result, ensure};

const SELECTION: &str = r#"def seen_keys(g, sh, logs, lists=(), *, work=None, app=None):
    mode, paths = ('merge', [str(len(logs)), *logs, *lists]) if work is None else ('partial', [work, Path.home(), f'{app:016X}'])
    profile = g.table('shader_seen.tsv')
    keys, *counts = _shader_selection(mode, g.table('shader_map.tsv'), profile, sh, *paths)
    say(_driver_plan('compileplan', op='selection', profile=str(profile), selected=len(keys), counts=counts))
    return keys


"#;

const TOOLCHAIN: &str = r#"def toolchain(repo, env=None):
    return tuple((tag, args if args is not None else [spirv_cross(repo, env)])
                 for tag, args in _driver_plan('compileplan', op='toolchain'))


"#;

const CHECKS: &str = r#"def check_metal(py, repo, env):
    if ALLOW_OTHER_METAL: return
    r = subprocess.run([py, str(repo / 'dm/gfx/tools/own_compilers.py'), '--check-metal'], capture_output=True, text=True, env=env, errors='replace')
    note = _driver_plan('compileplan', op='metal', code=r.returncode, stdout=r.stdout, stderr=getattr(r, 'stderr', '') or '')
    if note: say(note)


def shader_regressions(py, repo, lib_dir, chain, logs):
    report = _shader_selection('regressions', lib_dir, chain, logs)
    if not report: return
    preview, warning, error = _driver_plan('compileplan', op='regressions', report=report, chain=chain, logs=logs)
    PROG.say(preview)
    if not ALLOW_SHADER_REGRESSIONS: raise BuildError(error)
    say(warning)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    const MARK: &str = "# feo shader compile plan ";
    ensure!(!driver.contains(MARK), "Duplicate shader compile plan");
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_compileplan.rs"));
    let selection = format!("{MARK}{stamp}\n{SELECTION}");
    for (start, expected, body) in [
        (
            "def seen_keys(",
            "c1e1cc02ce76733f3c701df9ac3eac6727d490b3856a42f1b5370e29d55171c2",
            selection.as_str(),
        ),
        (
            "def toolchain(",
            "f2398dc9d3607d21613290c78fcda1581901cbde4e85d07926dc27866e47e30c",
            TOOLCHAIN,
        ),
        (
            "def check_metal(",
            "951f6d18e5a4902a888ba607d2e67fcfb5205ed7a834281d44d64803e606bfe4",
            CHECKS,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected shader hook {start}"
        );
        let at = driver.find(start).context("Missing shader compile hook")?;
        let tail = &driver[at..];
        let last = if start == "def check_metal(" {
            tail.find("# feo shader layers ")
                .context("Missing shader layer adapter")?
        } else {
            tail.find("\n\n\n")
                .context("Missing shader function boundary")?
                + 3
        };
        ensure!(
            crate::hash(&tail.as_bytes()[..last]) == expected,
            "Changed shader driver at {start}"
        );
        driver.replace_range(at..at + last, body);
    }
    Ok(())
}
