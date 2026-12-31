//! Keep argument expansion, the process environment and the context manager
//! with the driver. Rust owns destination policy and WORK leases.
use anyhow::{Context, Result, ensure};

const BUILD_SPACE: &str = r#"def _feo_space(action, **fields):
    return json.loads(_feo_pack('build-space', json.dumps(dict(action=action, **fields), default=str)))


def work_dir(args):
    work = args.work_dir or WORK_DIR
    return Path(os.path.expanduser(work)).resolve() if work else None


def _feo_folders(args, *, output=False, nsp_dir=None, gid=None):
    work = work_dir(args)
    root = getattr(args, 'build_root', None) or BUILD_ROOT
    out = (args.out or OUT_IPA) if output else None
    selected = _feo_space('folders', work=work,
                          root=Path(os.path.expanduser(root)).resolve() if root and not work else None,
                          out=os.path.expanduser(out) if out else None, input=nsp_dir, gid=gid,
                          sibling=getattr(args, 'in_programs', None) is not None)
    return tuple(Path(p).resolve() if p and i < 3 else Path(p) if p else None for i, p in enumerate(selected))


def build_root(args):
    if not (getattr(args, 'build_root', None) or BUILD_ROOT): return None
    return _feo_folders(args)[0]


def out_target(args):
    out = args.out or OUT_IPA
    if not out: return None, None
    _, file, folder, _ = _feo_space('folders', out=os.path.expanduser(out))
    return (Path(file).resolve() if file else None, Path(folder).resolve() if folder else None)


def build_folder(args, nsp_dir, gid):
    return _feo_folders(args, nsp_dir=nsp_dir, gid=gid)[3]


def cleanable_build_folder(work, *, explicit_work=None, existing=False, prepare_xcode=False, romfs_mode='bundle', raw_input=None, out_ipa=None):
    protected = explicit_work is not None or existing or prepare_xcode or romfs_mode == 'separate'
    try:
        paths = [q for p in (raw_input, out_ipa) if p is not None for q in (Path(p).absolute(), Path(p).resolve())]
        if _feo_space('cleanable', work=Path(work).absolute(), protected=bool(protected), inputs=paths):
            return Path(work)
    except (OSError, ValueError):
        pass
    return None


SCRATCH_PREFIX = 'nxnative-work-'
SLOW_SCRATCH_FS = vol_space.SLOW_SCRATCH_FS
SCRATCH_GB = 4


def sweep_scratch_work(root):
    _feo_space('sweep', root=Path(root).absolute())


@contextlib.contextmanager
def scratch_work(default_dir, gid, environ=None):
    raw = ((os.environ if environ is None else environ).get('WORK') or '').strip()
    if not raw:
        yield default_dir
        return
    root = Path(os.path.expanduser(raw)).absolute()
    path, identity = _feo_space('acquire', root=root, gid=gid)
    own = Path(path)
    try:
        say(f'scratch folder (WORK): {own}')
        yield own
    finally:
        with contextlib.suppress(BuildError):
            _feo_space('release', root=own.parent, name=own.name, identity=identity)


def scratch_environ(tmp, environ=None):
    environ = os.environ if environ is None else environ
    if (environ.get('WORK') or '').strip(): return environ
    fs = vol_space.fs_type(tmp)
    # Avoid any lookup of an unrelated volume on the normal APFS path.
    if fs not in SLOW_SCRATCH_FS: return environ
    root = Path(tempfile.gettempdir())
    root_fs = vol_space.fs_type(root)
    space = 0 if root_fs in SLOW_SCRATCH_FS else free_gb(root)
    choice = _feo_space('scratch', fs=fs, system_fs=root_fs, available=space, required=SCRATCH_GB)
    if choice == 'system': return dict(environ, WORK=str(root))
    if choice == 'slow':
        say(f'the build folder is on a {fs} drive and {root} is on {root_fs} too, keeping shader files in {tmp}')
    elif choice == 'full':
        say(f'{root} has less than {SCRATCH_GB} GB free, keeping shader files in {tmp}')
    return environ


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def work_dir(args):")
        .context("Missing work directory choices")?;
    let end = start
        + driver[start..]
            .find("def own_profile_folders(")
            .context("Missing profile folder boundary")?;
    driver.replace_range(start..end, BUILD_SPACE);
    for (old, new) in [
        (
            "    root = build_root(args)\n",
            "    root, out_file, out_dir, _ = _feo_folders(args, output=True)\n",
        ),
        ("    out_file, out_dir = out_target(args)\n", ""),
    ] {
        ensure!(
            driver.matches(old).count() == 1,
            "Missing build destination hook {old:?}"
        );
        *driver = driver.replacen(old, new, 1);
    }
    Ok(())
}
