//! Pass classified build rows to the Rust driver. Keep the driver's progress
//! callbacks, virtual profile object and interruptible atomic publication.
use anyhow::{Context, Result, ensure};

const GAME: &str = r#"def say_game(app, name, version, bundle_id, out, icon, build=None):
    fields, message = _driver_plan('reports', op='game', app=app, name=name, version=version,
                                   bundle_id=bundle_id, out=out or None, icon=icon or None, build=build or None)
    PROG.event('game', **dict(fields))
    say(message)


def report_fix_coverage(patched, mods, reg):
    reports = _build_reuse('coverage', patched=str(patched), modules=list(mods))
    for line in _driver_plan('reports', op='fixes', reports=reports, dir=reg.dir): say(line)


"#;

const STATUS: &str = r#"def report_profile_status(g, reg, pkg_ver, derived, provisional, artifact='Mac app', patched=None):
    profile = None
    if derived:
        packed, builds, modules = g.builds().get(pkg_ver, {}), reg.builds(), reg.words('modules')
        same = g.title_id == reg.title_id
        reuse = _build_reuse('profile', got=list(packed.items()), builds=[(v, list(row.items())) for v, row in builds.items()],
                             modules=list(modules), version=pkg_ver, same_title=same, patched=str(patched) if patched else None)
        profile = dict(id=reg.id, dir=reg.dir, title=g.title_id, same_title=same, version=pkg_ver,
                       display=packed.get('display', ''), reason=str(derived), reuse=reuse)
    for line in _driver_plan('reports', op='status', artifact=artifact, derived=profile,
                             provisional=(g.id, g.dir) if provisional else None): say(line)


"#;

const MARKER: &str = r#"def reconcile_provisional_marker(g, rom):
    marker = g.get('romfs_marker')
    replacement = _driver_plan('reports', op='marker', marker=marker, rom=rom)
    if replacement is None: return g
    path = g.dir / 'game.tsv'
    text, message = _driver_plan('reports', op='rewrite', marker=marker, replacement=replacement,
                                 text=path.read_text(encoding='utf-8'))
    atomic_text(path, text)
    say(message)
    return type(g)(g.dir)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_reports.rs"));
    let game = format!("# feo build reports {stamp}\n{GAME}");
    ensure!(
        !driver.contains("# feo build reports "),
        "Duplicate build reports adapter"
    );
    for (start, end, body) in [
        ("def say_game(", "def build_modules_match(", game.as_str()),
        (
            "def report_profile_status(",
            "def provisional_version(",
            STATUS,
        ),
        (
            "def reconcile_provisional_marker(",
            "_seed_hooks = build_seed_hooks.bind(globals())",
            MARKER,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1 && driver.matches(end).count() == 1,
            "Unexpected build reports hook {start}"
        );
        let at = driver.find(start).context("Missing build reports hook")?;
        let to = at
            + driver[at..]
                .find(end)
                .context("Missing build reports boundary")?;
        driver.replace_range(at..to, body);
    }
    Ok(())
}
