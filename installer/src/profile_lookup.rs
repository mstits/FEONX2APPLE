//! Keep Game objects and non-filesystem profile providers in the driver.
use anyhow::{Context, Result, ensure};

const LOOKUP: &str = r#"from functools import cache as _profile_cache
_FILE_TITLE, _FILE_BUILD = gamemod.by_title, gamemod.by_build


@_profile_cache
def _profile_library():
    import ctypes as c
    lib = c.CDLL(str(_FEO_PACK.with_name('libfeo_module.dylib')))
    lib.feo_profile_lookup.argtypes, lib.feo_profile_lookup.restype = (c.c_char_p,), c.c_void_p
    lib.feo_profile_free.argtypes, lib.feo_profile_free.restype = (c.c_void_p,), None
    return lib


def _profile_plan(req):
    import ctypes as c
    lib = _profile_library()
    raw = lib.feo_profile_lookup(json.dumps(req, default=str).encode())
    if not raw: raise BuildError('Rust profile lookup failed')
    try: success, data = json.loads(c.string_at(raw))
    finally: lib.feo_profile_free(raw)
    if not success: raise BuildError(data)
    return data


def _feo_profiles(args, nsp_dir, app, *, prepare=False, provider=None):
    def path(value):
        return Path(os.path.expanduser(value)).resolve() if value else None
    files = provider is not None and provider.by_title is _FILE_TITLE
    output = path(args.profile_out or PROFILE_OUT)
    work = None if prepare and output else work_dir(args)
    root = None if work or (prepare and output) else path(getattr(args, 'build_root', None) or BUILD_ROOT)
    req = dict(app=app, input=nsp_dir, work=work, prepare=prepare, root=root,
               output=output, roots=provider.search_dirs() if files else [])
    plan = _profile_plan(req)
    if prepare:
        dest, copied = plan['destination'], plan['copied']
        if copied: say(f'copying the profile from {copied} to {dest} (the original stays)')
        return Path(dest)
    own = {Path(p).resolve() for p in plan['own']}
    if provider is None: return own, None, None
    if not files: return own, provider.by_title(app, own), None
    match = plan['found']
    return own, provider.Game(match) if match else None, plan['aliases']


def own_profile_folders(args, nsp_dir, app):
    return _feo_profiles(args, nsp_dir, app)[0]


def profile_folder(args, nsp_dir, app):
    return _feo_profiles(args, nsp_dir, app, prepare=True)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def own_profile_folders(")
        .context("Missing profile lookup")?;
    let end = start
        + driver[start..]
            .find("def write_profile(")
            .context("Missing profile writer")?;
    driver.replace_range(start..end, LOOKUP);
    let start = driver
        .find("    own = own_profile_folders(")
        .context("Missing registration lookup")?;
    let end = start
        + driver[start..]
            .find("    alias = None if force or g else")
            .context("Missing build alias choice")?;
    driver.replace_range(start..end,"    own, g, aliases = _feo_profiles(args, nsp_dir, app, provider=None if force else gamemod)\n    provisional = shadowed = False\n");
    for (old, new) in [
        (
            "def same_build(nsp_dir, app, fam, keys, repo, env, skip=(), home=None):",
            "def same_build(nsp_dir, app, fam, keys, repo, env, skip=(), home=None, aliases=None):",
        ),
        (
            "same_build(nsp_dir, app, fam, keys, repo, env, own, **",
            "same_build(nsp_dir, app, fam, keys, repo, env, own, aliases=aliases, **",
        ),
        (
            "        g = gamemod.by_build(bid, skip) if bid else None",
            r#"        if aliases is None or gamemod.by_build is not _FILE_BUILD:
            g = gamemod.by_build(bid, skip) if bid else None
        else:
            g = gamemod.Game(aliases[bid]) if bid and bid in aliases else None"#,
        ),
    ] {
        ensure!(
            driver.matches(old).count() == 1,
            "Missing alias registration hook"
        );
        *driver = driver.replacen(old, new, 1);
    }
    let old = "if force and gamemod.by_title(app, own):";
    ensure!(
        driver.matches(old).count() == 1,
        "Missing forced profile check"
    );
    *driver = driver.replacen(
        old,
        "if force and _feo_profiles(args, nsp_dir, app, provider=gamemod)[1]:",
        1,
    );
    Ok(())
}
