//! Bind the driver's profile objects, path values and live NUP handles to
//! Rust. Always resolve a package's control fallback lazily.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (begin, end, replacement) in [
        (
            "def registered_display(",
            "def derive_profile(",
            r#"from subprocess import run as _run_metadata


def _feo_meta(operation, **facts):
    try:
        result = _run_metadata([_FEO_PACK, 'nacp-meta', operation],
                               input=json.dumps(facts, default=os.fspath), encoding='utf-8', capture_output=True)
    except OSError as e: raise BuildError(str(e)) from e
    if result.returncode: raise BuildError(result.stderr.strip().removeprefix('Error: ') or 'Metadata selection failed')
    try: return json.loads(result.stdout)
    except ValueError as e: raise BuildError('Invalid metadata response') from e


def _meta_rows(builds):
    return [(row.get('main'), row.get('display')) for row in builds.values()]


def registered_display(g, d):
    return _feo_meta('registered', game=d, rows=_meta_rows(g.builds()))


def app_display_version(g, game, base, update):
    return _feo_meta('version', mode='update' if update else 'seed',
                     game=game, base=base, rows=_meta_rows(g.builds()))


"#,
        ),
        (
            "def mac_app_name(",
            "def mac_shader_library(",
            r#"def mac_app_name(name):
    return _feo_meta('stem', name=name)


def extracted_app_name(requested, configured, game, base, profile_name='', edition=None):
    return _feo_meta('title', requested=requested, configured=configured, game=game, base=base, profile=profile_name, edition=edition)


def edition_control(work, app, fam, dump_dir=None, g=None):
    if app >> 56 != 1: return None
    programs = list(profile_programs(g if g is not None else app))
    if not programs: return None
    out = work / 'edition_control'
    if (n := fam.get('nup')) is not None:
        idx = _feo_meta('edition', programs=programs, siblings=[(i, row[0]) for i, row in n.siblings.items()])
        if idx is None: return None
        k, sbase = pack_nup.sibling_package(n, idx)
        if k not in n.packages or (sbase is not None and sbase not in n.packages): return None
        app_pkg = pack_nup.app_package(n)
        fallback = sbase
        if fallback is None:
            # A standalone update or an unscanned package has no base hint.
            empty = getattr(app_pkg, '_feo_base_empty', None)
            if empty is None: empty = app_pkg.nup.tree_bytes(app_pkg.root) == 0
            if empty: fallback = app_pkg
        out.mkdir(parents=True, exist_ok=True)
        pack_nup.control(k, out, fallback, app_pkg, say=lambda s: None)
    elif dump_dir is not None:
        work.mkdir(parents=True, exist_ok=True)
        if not _feo_meta('edition', programs=programs, dump=dump_dir, work=work): return None
    else: return None
    return out if (out / 'control.nacp').is_file() else None


"#,
        ),
        (
            "def kept_icon(",
            "def say_game(",
            r#"def kept_icon(app, work):
    src = _feo_meta('resource', app=app)
    if not src: return None
    out = work / 'kept-icon.png'
    out.unlink(missing_ok=True)
    try: r = subprocess.run(['sips', '-s', 'format', 'png', src, '--out', str(out)], capture_output=True)
    except OSError: return None
    return out if r.returncode == 0 and out.is_file() else None


def app_icon(given, spare, *dirs):
    path, fallback = _feo_meta('icon', given=given, spare=spare, dirs=dirs)
    return Path(path) if path else None, fallback


def app_version_of(game, base, g, pkg_ver, nup_label='', *, nup_base=None):
    version = _feo_meta('version', mode='package', game=game, base=base if nup_base is None else None,
                        display=g.builds().get(pkg_ver, {}).get('display'))
    return version or (pack_nup.package_version(nup_base) if nup_base is not None else '') or nup_label


def _feo_app_meta(g, game, base, pkg_ver, app_name, given, spare, edition=None, *, update=False, seed=None, nup_label='', nup_base=None):
    builds = g.builds()
    mode = 'update' if update else 'seed' if seed is not None else 'package'
    # Only an ordinary NUP needs a lazy base-package lookup. Its label
    # follows that lookup, while a Mac update never reads the base version.
    lazy = mode == 'package' and nup_base is not None
    version, stem, (path, fallback) = _feo_meta(
        'app', mode=mode, game=game, base=None if lazy else base, seed=seed, name=app_name,
        rows=_meta_rows(builds), display=builds.get(pkg_ver, {}).get('display'), label='' if lazy else nup_label,
        given=given, spare=spare, dirs=[edition, game, base])
    if lazy and not version: version = pack_nup.package_version(nup_base) or nup_label
    return version, stem, Path(path) if path else None, fallback


"#,
        ),
        (
            "    # the app version is the packed version's display version ",
            "    disposable_work = cleanable_build_folder(",
            r#"    update = mac_pack and picks[pkg_ver][1] is not None and not (existing and pkg_ver == 'v0')
    app_version, stem, icon, stand_in = _feo_app_meta(
        g, game, base, pkg_ver, app_name, user_icon, spare_icon, edition, update=update,
        seed=(seed_meta.get('app_version') or '') if from_seed_arg is not None else None, nup_label=nup_label,
        nup_base=fam['base'] if nup and not update and from_seed_arg is None else None)
    if mac_pack and not out_file: out_ipa = (out_home or work.parent) / f'{stem}{"-provisional" if shadowed else ""}.app'
    kept = False
    if mac_pack and getattr(args, 'in_programs', None) is None and not icon and out_ipa and Path(out_ipa).is_dir():
        icon = kept_icon(Path(out_ipa), work)
        kept = stand_in = icon is not None
"#,
        ),
    ] {
        let mut matches = driver.match_indices(begin);
        let (start, _) = matches
            .next()
            .with_context(|| format!("Missing Mac metadata marker {begin}"))?;
        ensure!(
            matches.next().is_none(),
            "Ambiguous Mac metadata marker {begin}"
        );
        let stop = start
            + driver[start..]
                .find(end)
                .with_context(|| format!("Missing Mac metadata boundary {end}"))?;
        driver.replace_range(start..stop, replacement);
    }
    Ok(())
}
