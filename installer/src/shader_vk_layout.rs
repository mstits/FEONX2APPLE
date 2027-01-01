//! Keep the SPIR-V tool calls and file handles in the existing worker. The
//! shader library owns allocation, MSL transformations and capture decisions.
use anyhow::{Context, Result, ensure};

const LAYOUTS: &str = r#"def tess_layout(src, struct_name, variables):
    row = _feo_shader('vk_layout', 'tess', src=src, name=struct_name, vars=list(variables))
    return tuple(row) if row is not None else None


def geom_capture_layout(src, struct_name, variables):
    return _feo_shader('vk_layout', 'geom', src=src, name=struct_name, vars=list(variables))


def _vk_layout(path, action, **fields):
    try: return _feo_shader('vk_layout', action, **fields)
    except ValueError as exc: red(f'{path}: {exc}')


"#;

const WORKER: &str = r#"    groups = [(kind, refl[name]) for name, kind in KINDS.items() if name in refl]
    allocation = _vk_layout(path, 'allocate', groups=groups, dec=decorations(words),
                            pcs=len(refl.get('push_constants', [])), limits=METAL_BINDING_LIMITS, mode=stage)
    for at, index in allocation['patches']: words[at] = index
    if allocation['error']: red(f"{path}: {allocation['error']}")
    plan, geom = allocation['plan'], None
    if stage == 'geom':
        if allocation['geom_set'] is None: return 'geom'
        words, info = vk_geom.lower_geometry_to_mesh(words, geom_set=allocation['geom_set'])
        if words is None: return 'geom'
        if isinstance(info, vk_geom.GeomInfo):
            geom = (info.in_verts, GEOM_OUT_KINDS[info.out_kind], info.max_verts, info.max_prims, info.invocations)

    spv = os.path.join(tmp, key + '.spv')
    msl = os.path.join(tmp, key + '.metal')
    with open(spv, 'wb') as f: f.write(struct.pack(f'<{len(words)}I', *words))
    cmd = [SPIRV_CROSS, spv, '--msl', '--msl-version', '30000' if stage == 'geom' else '20300',
           '--msl-decoration-binding', '--msl-texture-1d-as-2d', '--msl-texture-buffer-native',
           '--rename-entry-point', eps[0]['name'], f'vk_{key}', 'mesh' if stage == 'geom' else stage,
           '--output', msl, *allocation['flags']]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode: red(f'{path}: spirv-cross failed: {r.stderr.strip()[:300]}')
    with open(msl) as f: src = f.read()
    push = refl['types'][refl['push_constants'][0]['type']]['name'] if plan['pc'] is not None else None
    mode = tess_control_mode(words, shader_entries(words)[0][1]) if stage == 'tesc' else None
    result = _vk_layout(path, 'translate', plan=plan, key=key, src=src, field=field,
                        push=push, mode=mode, geom=geom, points=list(tess_points) if stage == 'tese' else [],
                        inputs=refl.get('inputs') if stage in ('tesc', 'tese') else None,
                        outputs=refl.get('outputs') if stage == 'tesc' else None)
    if 'skip' in result: return result['skip']
    field, src, msls = result['field'], result.get('src', src), []

    def emit(suffix, text):
        file = os.path.join(tmp, key + suffix + '.metal')
        with open(file, 'w') as f: f.write(text)
        msls.append(file)

    if stage != 'tese': emit('', src)
    for suffix, text in result['files']: emit(suffix, text)
    if stage == 'vert':
        if (tess_points or has_geom) and result['used'] is not None:
            capture_file = os.path.join(tmp, key + '_tv.metal')
            capture_cmd = cmd.copy()
            capture_cmd.remove('--flip-vert-y')
            capture_cmd[capture_cmd.index(msl)] = capture_file
            capture_cmd[capture_cmd.index(f'vk_{key}')] = f'vk_{key}_tv'
            capture_cmd.append('--msl-vertex-for-tessellation')
            capture = subprocess.run(capture_cmd, capture_output=True, text=True)
            if not capture.returncode:
                with open(capture_file) as f: kernel = f.read()
                row = _vk_layout(path, 'capture', plan=plan, key=key, src=kernel, push=push,
                                 used=result['used'], outputs=refl.get('outputs', []),
                                 tess=bool(tess_points), geom=bool(has_geom))
                if row is not None:
                    field, kernel = row
                    emit('_tv', kernel)
        for location in instance_locations(words):
            variant = viewport_variant(src, key, location)
            if variant is not None: emit(f'_vp{location}', variant)
    return key, field, result['resources'], msls, path


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (begin, end, body) in [
        ("def tess_layout(", "GEOM_OUT_KINDS = ", LAYOUTS),
        (
            "    dec = decorations(words)\n",
            "def module_entries(",
            WORKER,
        ),
    ] {
        ensure!(
            script.matches(begin).count() == 1,
            "Unexpected Vulkan layout marker {begin}"
        );
        let lo = script.find(begin).context("Vulkan layout start")?;
        let hi = script[lo..].find(end).context("Vulkan layout end")?;
        script.replace_range(lo..lo + hi, body);
    }
    Ok(())
}
