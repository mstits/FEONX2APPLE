//! Keep Python's virtual RomFS paths, engine-specific codecs and interruptible
//! clone/publication boundary. Rust owns discovery and the index transaction.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"class _RomfsBuffer(ctypes.Structure):
    _fields_ = [('data', ctypes.c_char_p), ('size', ctypes.c_size_t)]


def _romfs_defaults(stage, buffers=(), **args):
    c, lib = ctypes, _driver_library()
    lib.feo_driver_romfs.argtypes = (c.c_char_p, c.POINTER(_RomfsBuffer), c.c_size_t)
    lib.feo_driver_romfs.restype = c.c_void_p
    lib.feo_driver_romfs_free.argtypes, lib.feo_driver_romfs_free.restype = (c.c_void_p,), None
    data = (_RomfsBuffer * len(buffers))(*(_RomfsBuffer(b, len(b)) for b in buffers))
    raw = lib.feo_driver_romfs(json.dumps(dict(stage=stage, **args)).encode(), data, len(data))
    if not raw: raise BuildError('Invalid RomFS defaults request')
    try: ok, value = json.loads(c.string_at(raw))
    finally: lib.feo_driver_romfs_free(raw)
    if not ok: raise BuildError(value)
    return value


def packed_romfs(repo, game, app, *, profile_dir=None, trinity_overlay=None, source=None):
    source = rfs.source(game) if source is None else source
    present = ('bin/commandline.txt', TRINITY_SCRIPT, 'config/trinity_config/data.trowc')
    files = ('commandline.txt', 'bin/gameconf.cfg', 'content/content0/shaderswitch2.cache', 'arc/data.trpfs', TRINITY_DESCRIPTOR)
    plan = _romfs_defaults('discover', repo=str(repo), app=app, alias=None if profile_dir is None else str(profile_dir),
                           image=rfs.is_image(source), overlay=trinity_overlay is not None,
                           present=[str(p) for p in present if (source / p).exists()],
                           files=[str(p) for p in files if (source / p).is_file()])
    if plan is None: return source
    dst = game / 'RomFS.defaults.img'
    stamp = dst.with_suffix('.key')
    source_id = romfs_image.file_identity(source)
    extras = [(p, Path(plan['defaults']) / p) for p in plan['files']]
    inputs = [Path(romfs_image.__file__), *(f for _, f in extras)]
    adapter = path = None
    if plan['adapter']:
        name, rules = plan['adapter']
        adapter = dict(feral=feral_defaults, kt=kt_defaults, ini=ini_defaults, basil=basil_defaults,
                       ue3=ue3_defaults, gro=gro_defaults)[name]
        path = getattr(adapter, 'PATH', None)
        if adapter.__file__ is None: raise BuildError(f'{adapter.__name__} has no source file to fingerprint')
        inputs.extend((Path(rules), Path(adapter.__file__)))
    inputs.extend(map(Path, plan['tools']))
    key = fingerprint(source_id, plan['names'], ('files', inputs))
    if dst.is_file() and reused(stamp, fingerprint(key, romfs_image.file_identity(dst))) is not None:
        return rfs.Path(dst)

    paths, changes, additions, scripts, count = [], [], [], [], 0
    try:
        image = rfs.Image(source)
        if plan['trinity']:
            with tempfile.TemporaryDirectory(prefix='trinity-steps-', dir=game) as tmp:
                overlay = Path(tmp)
                trinity_overlay(source, overlay)
                if (overlay / TRINITY_SCRIPT).is_file():
                    scripts.append((image.find(str(TRINITY_DESCRIPTOR)), (overlay / TRINITY_DESCRIPTOR).read_bytes()))
                    additions.append((str(TRINITY_SCRIPT), (overlay / TRINITY_SCRIPT).read_bytes()))
        if plan['red']: additions.append(('bin/commandline.txt', (source / 'commandline.txt').read_bytes()))
        if adapter is not None: settings, count = _romfs_defaults('settings', text=Path(rules).read_text(), adapter=name)
        if adapter is gro_defaults:
            relative, data = adapter.build_overlay(source, settings)
            if data:
                path = relative.as_posix()
                image.find(relative.parent.as_posix())
                try: entry = image.entry(image.find(path))
                except FileNotFoundError: additions.append((path, data))
                else:
                    if entry[-2:] != (1, 0) or entry[1] != len(data) or (source / path).read_bytes() != data:
                        raise ValueError(f'{path} already exists with different contents')
        elif adapter is not None:
            if adapter is ue3_defaults: paths = adapter.archive_paths(source, settings)
            elif adapter is ini_defaults: paths = [adapter.config_path(settings)]
            else: paths = [path if path is not None else adapter.archive_path(settings)]
            for path in paths:
                index = image.find(path)
                if image.entry(index)[-2:] != (1, 0): raise ValueError('the game specification is not an intact file')
                data = (source / path).read_bytes()
                updated = adapter.apply(data, settings)
                if updated != data: changes.append((index, bytes(updated)))
        for relative, file in extras:
            try: image.find(relative)
            except FileNotFoundError:
                image.find(str(Path(relative).parent))
                additions.append((relative, file.read_bytes()))
    except (FileNotFoundError, NotADirectoryError, ValueError) as error:
        say(f"[RED] Cannot set native defaults in {path or plan['title']} ({error}). Using the original game image.")
        return source
    replacements = changes + scripts
    if not replacements and not additions: return source
    with tempfile.TemporaryDirectory(prefix='romfs-defaults-', dir=game) as tmp:
        staged = Path(tmp) / dst.name
        pack_dump.clone(source, staged)
        if romfs_image.file_identity(source) != source_id:
            raise BuildError(f'RomFS changed while preparing game defaults: {source}')
        messages = _romfs_defaults('write', [image.index, *(b for _, b in replacements + additions)],
                                   staged=str(staged), count=image.count, replacements=[k for k, _ in replacements],
                                   additions=[p for p, _ in additions], trinity=plan['trinity'], paths=paths,
                                   settings=count, changes=len(changes))
        os.replace(staged, dst)
    atomic_text(stamp, fingerprint(key, romfs_image.file_identity(dst)) + '\n')
    for message in messages: say(message)
    return rfs.Path(dst)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = "def packed_romfs(repo, game, app, *, profile_dir=None, trinity_overlay=None, source=None):";
    let end = "def stage_external_dlc(";
    ensure!(
        !driver.contains("class _RomfsBuffer(")
            && driver.matches(start).count() == 1
            && driver.matches(end).count() == 1,
        "Unexpected defaults driver boundaries"
    );
    let at = driver.find(start).context("Missing defaults driver")?;
    let to = at
        + driver[at..]
            .find(end)
            .context("Missing defaults boundary")?;
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_romfs.rs"));
    let index = crate::hash(include_bytes!("../../native/romfs.rs"));
    driver.replace_range(
        at..to,
        &format!("# feo RomFS defaults {stamp} {index}\n{BRIDGE}"),
    );
    Ok(())
}
