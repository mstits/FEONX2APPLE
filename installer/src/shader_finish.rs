//! Adapt the pinned build after the existing header, geometry and cache
//! hooks. Keep the original worker's subprocess, file and cache ownership.
use anyhow::{Context, Result, ensure};

fn section(script: &mut String, start: &str, end: &str, replacement: &str) -> Result<()> {
    ensure!(
        script.matches(start).count() == 1,
        "Missing or ambiguous shader finish hook {start}"
    );
    let begin = script.find(start).context("Missing shader finish hook")?;
    let len = script[begin..]
        .find(end)
        .with_context(|| format!("Missing shader finish boundary {end}"))?;
    script.replace_range(begin..begin + len, replacement);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def geometry_finish(key, w, j, c1):",
        "def cross_msl(",
        r#"import functools

@functools.lru_cache(maxsize=32)
def _finish_plan(stage, mesh, targets, ios):
    return _feo_shader('finish', 'pipeline', shader=stage, mesh=mesh, targets=targets, ios=ios)

def _finish_rewrite(src, passes):
    tools = {'check_msl': dmsh_atomic, 'pool_arrays': dmsh_reflect, 'wide_loads': dmsh_wide}
    blend = 0
    for name, failure in passes:
        try: value = getattr(tools.get(name, dmsh_rewrite), name)(src)
        except ValueError as e:
            if not failure: raise
            return None, 0, (failure, str(e) if name == 'check_msl' else str(e)[:160], None)
        if name == 'blend_zero': src, blend = value
        else: src = value[0] if isinstance(value, tuple) else value
    return src, blend, None

def geometry_finish(key, w, j, c1):
    with open(j['code'], 'rb') as f: header = list(f.read(20))
    plan = _feo_shader('finish', 'geometry', key=key, header=header, targets=list(TARGETS), ios=bool(IOSOUT))
    jobs = [dict(j, key=v['key'], geometry_topology=v['geometry_topology']) for v in plan['variants']]
    jp = os.path.join(w, key + '_geometry.json')
    atomic_json(jp, jobs)
    rx = dmsh_pch.spawn_run([XLATE, jp, w], capture_output=True, text=True)
    if rx.returncode: return 'geometry failed', rx.stderr.strip()[:160], None

    def save(suffix, text, meta):
        name = key + suffix
        path = os.path.join(stage_dir('mac'), name + '.metal')
        with open(path, 'w') as out: out.write(text)
        for target, build in plan['outputs']:
            base = os.path.join(stage_dir(target), name)
            if build: MTL.compile(target, path, base + '.metallib')
            atomic_json(base + '.json', MTL.with_compiler(target, meta))

    def cross(file):
        spv = os.path.join(w, file)
        dmsh_geometry.flatten_sets(spv)
        return dmsh_pch.spawn_run([SPIRV_CROSS, *XC, spv], capture_output=True, text=True)

    base = None
    for v in plan['variants']:
        k, layout, suffix = v['key'], dict(v['layout']), v['suffix']
        r = cross(k + '.spv')
        if r.returncode: return 'geometry MSL failed', r.stderr.strip()[:160], None
        with open(os.path.join(w, k + '.res.json')) as f: res = json.load(f)
        try:
            passes = plan['bounded'] if any(b['flags'] & 2 for b in res['sbufs']) else plan['kernel']
            selected = _finish_rewrite(r.stdout, passes)[0]
            selected = dmsh_rewrite.sparse_storage_inline(dmsh_metalwa.apply(selected)[0], 'gs')
        except ValueError as e: return 'geometry MSL failed', str(e)[:160], None
        plain = dmsh_geometry.topology_pointer(dmsh_reflect.pool_arrays(selected))
        src = dmsh_geometry.capture_input(plain)
        refl = dict(key=key + suffix, route='B', chain=CHAIN, dm_ctl=key,
            source=f'{loc[key][0]}#{loc[key][1]}', pc_paired=pc_of[key], stage='gs',
            entry='main0', msl_entry_kind='kernel', threadgroup_size=[32, 1, 1],
            geometry=dict(layout, stride=res['geometry_stride']), c1=c1.hex(), notes=res['notes'],
            drv_reads=dmsh_reflect.drv_reads(src), drv_unfillable=[],
            bindings=dmsh_reflect.reflect(key, 'gs', src, res), vertex_inputs=[], raster={})
        save(suffix, src, refl)
        if v['lean']:
            try: lean, reads = dmsh_geometry.lean(plain, res['geometry_stride'])
            except ValueError as e: lean = None; refl['notes'] = refl['notes'] + [str(e)]
            if lean:
                save(v['lean'], lean, dict(refl, key=key + v['lean'],
                    geometry=dict(layout, stride=1, lean=True, capture_reads=reads),
                    drv_reads=dmsh_reflect.drv_reads(lean), bindings=dmsh_reflect.reflect(key, 'gs', lean, res)))
        if not v['base']: continue
        base = dict(refl, key=key + '_b')
        save('_b', src, base)
        r = cross(k + '.reader.spv')
        if r.returncode: return 'geometry reader failed', r.stderr.strip()[:160], None
        try: selected = _finish_rewrite(r.stdout, plan['reader'])[0]
        except ValueError as e: return 'geometry reader failed', str(e)[:160], None
        reader = dmsh_geometry.reader(dmsh_reflect.pool_arrays(selected))
        analysis, full = dmsh_entry.vs_depth(dmsh_entry.vs_layer(dmsh_entry.vs_init(reader)))
        view = dict(sbufs=[], textures=res.get('textures', []), images=res.get('images', []))
        meta = dict(key=key + '_bgv', route='B', chain=CHAIN, dm_ctl=key, stage='vs', entry='main0',
                    entry_z='main0_z', msl_entry_kind='vertex', geometry_reader=True, geometry_output=layout['output'])
        if dmsh_entry.layer_out(analysis): meta['layer_out'] = True
        meta.update(c1='', notes=[], drv_reads={}, drv_unfillable=[],
                    bindings=dmsh_reflect.reflect(key, 'vs', analysis, view), vertex_inputs=[], raster={})
        if j.get('tf'):
            full += vs_tf(analysis, j['tf'], geometry=True)
            meta.update(entry_tf='main0_tf', tf_strides=[e['stride'] if e else 0 for e in j['tf']])
        save('_bgv', full, meta)
    return 'ok', '', base

"#,
    )?;
    section(
        script,
        "    msl = os.path.join(w, key + '.metal'); lib = ",
        "    if j['stage'] == 'gs':",
        "    msl = os.path.join(w, key + '.metal')\n",
    )?;
    section(
        script,
        "    if j['stage'] in ('vs', 'ds'): spv_single_lane(",
        "    r = cross_msl(",
        r#"    mesh = j.get('mesh_stage')
    plan = _finish_plan(j['stage'], mesh and mesh['kind'], tuple(sorted(TARGETS)), bool(IOSOUT))
    if plan['single_lane']: spv_single_lane(os.path.join(w, key + '.spv'))
"#,
    )?;
    section(
        script,
        "    try: src = dmsh_atomic.check_msl(src)",
        "        try:\n            t = dmsh_metalwa.apply(src)[0]",
        r#"    src, _, failure = _finish_rewrite(src, plan['before'])
    if failure: return failure
    with open(os.path.join(w, key + '.res.json')) as f: res = json.load(f)
    src, fixed = dmsh_rewrite.bounded_uniform_reads(src)
    updates, read_only, after = _feo_shader('finish', 'resources', shader=j['stage'], fixed=fixed,
        cbufs=res['cbufs'], sbufs=res['sbufs'], pool=abi.GMEM_MAP_CB_SLOT)
    for index, size in updates: res['cbufs'][index]['fixed'] = size
    src = dmsh_wide.constant_reads(src, set(read_only), dmsh_chain.storage_constant_mode())
    src, blend0, failure = _finish_rewrite(src, after)
    if failure: return failure
    with open(msl, 'w') as f: f.write(src)
    spill, loop_sites, tess = 0, [], None
    if plan['tess']:
        try:
            src, tess = getattr(dmsh_tess, plan['tess'])(src, os.path.join(w, key + '.spv'), j.get('tess_mode'))
            with open(msl, 'w') as f: f.write(src)
        except ValueError as e: tess = {'unsupported': str(e)[:160]}
    if plan['workarounds']:
"#,
    )?;
    section(
        script,
        "    elif j['stage'] == 'cs':\n        try: src, spill =",
        "        try: src, spill =",
        "    elif plan['compute']:\n",
    )?;
    section(
        script,
        "    try: binds = dmsh_reflect.reflect(key, mesh['kind']",
        "    write_refl(key, refl, cut_targets)\n    return 'ok'",
        r#"    try: binds = dmsh_reflect.reflect(key, plan['stage'], src, res)
    except ValueError as e: return 'reflection failed', str(e)[:160], None

    lost = []
    while True:
        try:
            if plan['libraries'] == 'pixel':
                with open(msl) as f: side, cut_targets = ps_libraries(key, msl, f.read(), binds), set()
            elif plan['libraries'] == 'vertex':
                with open(msl) as f: side, cut_targets = vs_libraries(key, msl, f.read())
            else:
                side, cut_targets = {}, set()
                for t in plan['targets']:
                    MTL.compile(t, msl, os.path.join(stage_dir(t), key + '_b.metallib'))
            break
        except subprocess.CalledProcessError as e:
            lost = _feo_shader('finish', 'retry', layer=bool(lay), typed=bool(fu), early=bool(early_src))
            if not lost: return 'metal failed', str(e)[:160], None
            with open(msl, 'w') as f: f.write(plain)
            lay = fu = None
            early_src = ''
    clone(msl, os.path.join(stage_dir('mac'), key + '_b.metal'))
    rows, notes, inputs, extras = _feo_shader.groups('finish', src, key=key, shader=j['stage'],
        chain=CHAIN, origin=f'{name}#{k}', pc=pc_of[key],
        mesh={f:mesh[f] for f in ('kind','threads','payload','task','prim','spill') if mesh and f in mesh},
        domain=bool(tess and 'unsupported' not in tess), viewport=viewport_mask, discard=bool(discard),
        tf=j.get('tf'), layer=bool(lay), typed=[k for k,v in dmsh_entry.typed_ops(fu).items() if v] if fu else None,
        blend=bool(blend0), lost=lost, store=bool(res.get('first_store')), spill=bool(spill), loops=bool(loop_sites),
        local=j.get('local'), defaults=bool(j.get('no_facts')), early=bool(early_src), read_only=early == 'read_only')
    refl = dict(rows)
    if 'mesh_stage' in refl: refl['mesh_stage'] = dict(refl['mesh_stage'])
    for field, value in (('layer_from', lay), ('first_store', res.get('first_store')),
                         ('tg_spill', spill), ('loop_sites', loop_sites)):
        if field in refl: refl[field] = value
    dr = dmsh_reflect.drv_reads(src)
    raster = dmsh_reflect.raster_facts(j['stage'], src, c1).copy()
    if j['stage'] == 'ps':
        with open(j['code'], 'rb') as f: raster['omap'] = ps_omap(f.read(0x50))
    refl.update(c1=c1.hex(), notes=res['notes'] + notes, drv_reads=dr,
        drv_unfillable=dmsh_reflect.unfillable(dr, plan['stage']), bindings=binds,
        vertex_inputs=[dict(location=location, msl_type=ty) for location,ty in inputs], raster=raster, vs_pad=pad)
    if tess: refl['tess'] = tess
    refl.update(side)
    refl.update(extras)
"#,
    )
}
