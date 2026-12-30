//! Route survey, cached-profile and registered builds through the same Rust
//! planner. Only the driver has the upstream profile and package objects.
use anyhow::{Context, Result};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "def input_version(",
            "\ndef pick_nsps(",
            r#"def _version_plan(have, requested, profile=None, provisional=None, reason_only=False):
    cmd = [_FEO_PACK, 'versions']
    request = dict(have=list(have), requested=requested, profile=profile,
                   provisional=provisional, reason_only=reason_only)
    try:
        proc = subprocess.run(cmd, input=json.dumps(request), capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if proc.returncode: raise BuildError(proc.stderr.strip().removeprefix('Error: ') or 'Version selection failed')
    try: version, derived, versions = json.loads(proc.stdout)
    except (TypeError, ValueError) as e: raise BuildError('Invalid version plan') from e
    return version, derived, versions


def input_version(have, requested):
    return _version_plan(have, requested)[0]

"#,
        ),
        (
            "def profile_derivation_reason(",
            "\ndef report_profile_status(",
            r#"def _version_profile(g, alias, app):
    return dict(id=g.id, title=g.title_id if alias else 0, alias=(g.title_id if app is None else app) if alias else None,
                builds=[(v, b.get('display', '')) for v, b in g.builds().items()],
                mapped=g.table('shader_map.tsv').is_file(), need=g.words('shader_versions'),
                covers=g.words('shader_covers', ''))


def profile_derivation_reason(g, pkg_ver, have, alias=None, app=None):
    return _version_plan(have, pkg_ver, _version_profile(g, alias, app), reason_only=True)[1]


def _feo_versions(have, requested, g, provisional, alias, app):
    return _version_plan(have, requested, _version_profile(g, alias, app),
                         str(g.dir.parent) if provisional else None)

"#,
        ),
        (
            "def provisional_version(",
            "\ndef reconcile_provisional_marker(",
            r#"def provisional_version(have, builds, requested, profile_root):
    profile = dict(id='', title=0, builds=[(v, '') for v in builds], mapped=False, need=[], covers=[])
    return _version_plan(have, requested, profile, str(profile_root))[0]

"#,
        ),
        (
            "    builds, need = g.builds(), g.words('shader_versions')\n    have, derived = nsp_versions(fam), False",
            "    work = build_folder(",
            r#"    have = nsp_versions(fam)
    pkg_ver, derived, versions = _feo_versions(have, requested, g, provisional, alias, app)
    if derived: say(f'{derived}: packing {pkg_ver} from a profile derived from it')
    need = g.words('shader_versions')
    has_committed_map = g.table('shader_map.tsv').is_file()
"#,
        ),
    ] {
        let begin = driver.find(start).context("Missing version selection")?;
        let finish = begin
            + driver[begin..]
                .find(end)
                .context("Missing version boundary")?;
        driver.replace_range(begin..finish, body);
    }
    Ok(())
}
