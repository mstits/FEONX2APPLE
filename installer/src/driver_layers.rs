//! Install the in-process layer planner after the Mac shader library and
//! app adapters. Preserve RomFS path objects and the live progress callbacks.
use anyhow::{Context, Result, ensure};

const LAYERS: &str = r#"def layer_shader_content(root, api, repo=None):
    def scan(archives=None):
        return _driver_plan('layers', op='content', root=root, api=api, mvgl=repo is not None, archives=archives)
    work = scan()
    if isinstance(work, str): return work
    # Only GRO and MVGL need a decoder from the shader tools.
    archives = {}
    if api == 'vk':
        import vk_gro
        for rel in work:
            path = Path(root) / rel
            try:
                with path.open('rb') as f: archives[rel] = vk_gro.is_shader_archive(path, f.read(8))
            except OSError: pass
    else:
        decoder = _load_mvgl(repo)
        for rel in work:
            try: archive = decoder.Archive(Path(root) / rel)
            except (OSError, ValueError): continue
            with archive:
                archives[rel] = [(n, list(hashlib.sha256(archive.read(n)).digest()))
                                 for n in sorted(archive.files) if n.endswith('.shad')]
    return scan(archives)


def layer_root_inputs(roots, dlc_roms, provisional, api=None, repo=None):
    roots = list(roots)
    steps = _driver_plan('layers', op='roots', provisional=bool(provisional), api=api,
                         roots=[(r, rfs.isdir(r)) for r in roots])
    inputs = []
    for tag, v in steps:
        if tag == 'shader-content': inputs.append((tag, api, layer_shader_content(roots[v], api, repo)))
        elif tag == 'romfs-image': inputs.append((tag, v))
        else: inputs.append((tag, [roots[v]] if tag == 'files' else roots[v]))
    return inputs + dlc_inputs(dlc_roms)


def layer_mod_roots(mods, api, repo=None):
    mods = list(mods)
    active, inputs = _driver_plan('layers', op='mods', api=api, digests=[layer_shader_content(p, api, repo) for p in mods])
    return [mods[i] for i in active], list(map(tuple, inputs))


def layer_shaders(py, repo, api, name, roots, sh, key, logs, env, mac, options=(), mac_out=None, from_seed=False):
    out, script, folder = map(Path, _driver_plan('layers', op='translate', api=api, mac=bool(mac),
                                               repo=repo, sh=sh, mac_out=mac_out or None))
    fields = dict(api=api, name=name, out=out, key=key, from_seed=bool(from_seed), root=roots[0] if roots else None, logs=logs)
    with _library_stage() as ask:
        stamp, log, note = ask('layer', input=fields, finish=False)
        reused = note is not None
        if not reused:
            PROG.set(step='translating')
            rmtree(Path(stamp)); rmtree(folder)
            run([py, script, *roots, out, *options], Path(log), env=dict(env, TMPDIR=env['WORK']))
            note = ask('layer', input=fields, finish=True)
        PROG.end(_driver_plan('layers', op='publish', key=key, stamp=stamp, note=note, reused=reused))
        return out


def require_glslang(env):
    _driver_plan('layers', op='validator', found=bool(shutil.which('glslangValidator', path=env['PATH'])))


def _build_layer(py, repo, api, roots, sh, env, logs, reuse, mac, provisional, dlc_roms, mods, from_seed, fixed=False, mac_out=None):
    plan = _driver_plan('layers', op='build', api=api, fixed=bool(fixed), reuse=bool(reuse),
                        from_seed=bool(from_seed), first=roots[0] if roots else None)
    PROG.stage(plan['stage'], step='checking the inputs')
    if plan['check']: require_glslang(env)
    active, inputs = layer_mod_roots(mods, api, repo) if mods and plan['mods'] else ([], [])
    key = None
    if plan['compiler']:
        key = fingerprint(*layer_root_inputs(roots, dlc_roms, provisional, api=api, repo=repo), *inputs,
                          ('files', layer_tool_files(repo, api)), *toolchain(repo, env), tuple(plan['compiler']), env=env)
    kw = {'mac_out': mac_out} if mac_out is not None else {}
    return layer_shaders(py, repo, api, plan['name'], [*roots, *dlc_roms, *active], sh, key, logs, env, mac,
                         tuple(plan['options']), from_seed=from_seed, **kw)


def build_vk_shaders(py, repo, roots, sh, env, logs, g, reuse=True, mac=True, provisional=False, dlc_roms=(), mods=(), from_seed=False):
    return _build_layer(py, repo, 'vk', roots, sh, env, logs, reuse, mac, provisional, dlc_roms, mods, from_seed)


def build_gl_shaders(py, repo, roots, sh, env, logs, g, reuse=True, mac=True, provisional=False, fixed=False, mac_out=None, dlc_roms=(), mods=(), from_seed=False):
    return _build_layer(py, repo, 'gl', roots, sh, env, logs, reuse, mac, provisional, dlc_roms, mods, from_seed, fixed, mac_out)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let first = driver
        .find("GL_SHADER_EXTS = ")
        .context("Missing layer shader extensions")?;
    let end = driver
        .find("def _env_text(path):")
        .context("Missing layer shader boundary")?;
    ensure!(
        first < end
            && crate::hash(&driver.as_bytes()[first..end])
                == "5cb2dc797d4eebcac2b56afbe829bcf010f59fc2016122f678c3322826e1b3ae",
        "Unexpected layer shader driver"
    );
    let (_, loader) = driver[first..end]
        .split_once("\n\n\n")
        .context("Missing MVGL loader")?;
    let (loader, _) = loader
        .split_once("def layer_shader_content(")
        .context("Missing shader content marker")?;
    let digest = crate::hash(include_bytes!("../../packer/src/driver_layers.rs"));
    driver.replace_range(
        first..end,
        &format!("# feo shader layers {digest}\n{loader}{LAYERS}"),
    );
    Ok(())
}
