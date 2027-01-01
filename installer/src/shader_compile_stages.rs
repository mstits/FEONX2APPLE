//! Keep subprocesses, Metal cache objects and opaque generator output in
//! the worker. The Rust plan orders attempts, split outputs and reflection.
use anyhow::{Context, Result, ensure};

fn section(script: &mut String, from: &str, until: &str, body: &str) -> Result<()> {
    ensure!(
        script.matches(from).count() == 1,
        "Missing or ambiguous shader stage hook {from}"
    );
    let start = script.find(from).context("Missing shader stage start")?;
    let length = script[start..]
        .find(until)
        .with_context(|| format!("Missing shader stage boundary {until}"))?;
    script.replace_range(start..start + length, body);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def _group_stats(rows):",
        "def vs_libraries(",
        r#"def _group_stats(rows):
    stats = dict(pull=PULL_STATS, vin=VIN_STATS, bias=BC_STATS, side=SIDE_STATS, fetch=BF_STATS, pv=PV_STATS)
    for kind, field, count in rows: stats[kind][field] += count

def _group_libraries(key, msl, sources, plan):
    def warn(kind, template, reason, counter='failed'):
        _group_stats([(kind, counter, 1)])
        print(f'[RED] {key}: ' + template.replace('{}', str(reason)[:120]), flush=True)
    why = plan['why']
    for attempt in plan['attempts']:
        _group_stats(attempt['before'])
        try:
            for job in attempt['jobs']:
                _group_drop(key, job[0], attempt['prune'])
                _group_compile(key, msl, sources, job)
        except (subprocess.CalledProcessError, ValueError) as error:
            if not attempt['retry']: raise
            if attempt['retry'] == 'unit': why = str(error)[:120]
            else: warn(attempt['retry'], attempt['failure'], error)
            continue
        _group_drop(key, plan['targets'], attempt['drop'])
        _group_stats(attempt['stats'])
        if why: warn('pull', attempt['warning'], why, 'unit failed')
        break
    refl = dict(attempt['fields'])
    for item in attempt.get('optional', plan.get('optional')):
        kind, job = item['kind'], item['job']
        _group_stats(item['before'])
        if kind == 'pv' and job:
            try: sources[kind], locs = dmsh_rewrite.per_vertex_prim(sources['full'])
            except ValueError as error:
                warn(kind, item['rewrite'], error)
                job = None
            else:
                if sources[kind]: refl['per_vertex'] = locs
                else: job = None
        if job:
            try: _group_compile(key, msl, sources, job)
            except subprocess.CalledProcessError as error: warn(kind, item['failure'], error)
            else:
                _group_stats(item['after'])
                refl[item['field']] = item['value']
                continue
        elif item.get('warning') is not None:
            print(f'[RED] {key}: ' + item['warning'], flush=True)
        _group_drop(key, item['dirs'], [item['suffix']])
    return refl, set(attempt['cuts'])

"#,
    )?;
    section(
        script,
        "    plan = _feo_shader('groups', 'vertex'",
        "pc_of, loc, RT_KEYS =",
        r#"    plan = _feo_shader('compile_stages', 'vertex', targets=_group_targets(), ios_pull=IOS_PULL, pull=pull,
        shadow=shadow, shadows=shadows, info=list(info.items()) if pv else info, has_pull=bool(pv), has_vin=bool(vv),
        whole=whole and whole[1:], rest=rest and rest[1:], combine=combine, why=why, ios=bool(IOSOUT))
    sources = dict(pull=pv, vin=vv, whole=whole and whole[0], rest=rest and rest[0])
    rows, cuts = _group_libraries(key, msl, sources, plan)
    refl = {k:dict(rows[k]) for k in ('pull','vin','bias_depth') if k in rows}
    if 'vin' in refl: refl['vin']['shadow'] = shadows
    return refl, cuts

def ps_libraries(key, msl, full, bindings):
    src, info = dmsh_side.unit(full)
    folded, fetch = dmsh_fetch.fold(src or full, bindings, om_only_ok=key in BF_WANT)
    groups = _feo_shader.groups('pixel', full, targets=_group_targets(), side=info if src else None,
                                folded=bool(folded), fetch=bool(fetch))
    plan = _feo_shader('compile_stages', 'pixel_jobs', plan=groups, side=info)
    sources = dict(side=src or full, folded=folded, full=full)
    refl, _ = _group_libraries(key, msl, sources, plan)
    if 'fetch' in refl: refl['fetch'] = fetch
    return refl

"#,
    )?;
    section(
        script,
        "    return _feo_shader('finish', 'pipeline'",
        "def geometry_finish(",
        r#"    return _feo_shader('compile_stages', 'pipeline', shader=stage, mesh=mesh, targets=targets, ios=ios)

def _finish_rewrite(src, passes, stage='gs', key=None, j=None, spv=None):
    tools = dict(atomic=dmsh_atomic, reflect=dmsh_reflect, wide=dmsh_wide, rewrite=dmsh_rewrite,
                 metalwa=dmsh_metalwa, meshstage=dmsh_meshstage, tess=dmsh_tess, entry=dmsh_entry)
    facts = {}
    for module, name, marker, field, failure in passes:
        if marker and marker not in src: continue
        try:
            args = ()
            if module == 'tess': args = (spv, j.get('tess_mode'))
            elif module == 'meshstage':
                mesh = j['mesh_stage']
                if mesh.get('refused'): return None, None, (failure, mesh['refused'], None)
                args = (mesh, partner_reads(key))
            elif name == 'max_threads': args = (j.get('local'),)
            elif name in ('raw_noinline','sparse_storage_inline'): args = (stage,)
            value = getattr(tools[module], name)(src, *args)
            if name == 'raw_noinline': value = dmsh_rewrite.raw_cache_by_value(value)
        except ValueError as error:
            if module == 'tess':
                facts[field] = {'unsupported': str(error)[:160]}
                continue
            if not failure: raise
            return None, None, (failure, str(error) if name == 'check_msl' else str(error)[:160], None)
        src = value[0] if isinstance(value, tuple) else value
        if field: facts[field] = value[1]
    return src, facts, None

"#,
    )?;
    section(
        script,
        "    plan = _feo_shader('finish', 'geometry'",
        "    jobs = [dict(j,",
        r#"    plan = _feo_shader('compile_stages', 'geometry', key=key, header=header, targets=list(TARGETS),
        ios=bool(IOSOUT), chain=CHAIN, origin=f'{loc[key][0]}#{loc[key][1]}', pc=pc_of[key], tf=j.get('tf'))
"#,
    )?;
    section(
        script,
        "    for v in plan['variants']:",
        "        r = cross(k + '.spv')",
        r#"    for v, variants in zip(plan['variants'], plan['kernels'], strict=True):
        k = v['key']
"#,
    )?;
    section(
        script,
        "        refl = dict(key=key + suffix,",
        "        r = cross(k + '.reader.spv')",
        r#"        refl = dict(plan['header'])
        refl.update(geometry=None, c1=c1.hex(), notes=res['notes'], drv_reads=dmsh_reflect.drv_reads(src),
                    drv_unfillable=[], bindings=dmsh_reflect.reflect(key, 'gs', src, res), vertex_inputs=[], raster={})
        for suffix, layout in variants:
            if suffix == v['lean']:
                try: lean, reads = dmsh_geometry.lean(plain, res['geometry_stride'])
                except ValueError as error: refl['notes'] = refl['notes'] + [str(error)]
                else:
                    if lean:
                        save(suffix, lean, dict(refl, key=key + suffix, geometry=dict(layout, capture_reads=reads),
                            drv_reads=dmsh_reflect.drv_reads(lean), bindings=dmsh_reflect.reflect(key, 'gs', lean, res)))
            else:
                meta = dict(refl, key=key + suffix, geometry=dict(layout, stride=res['geometry_stride']))
                save(suffix, src, meta)
                if suffix == '_b': base = meta
        if not v['base']: continue
"#,
    )?;
    section(
        script,
        "        meta = dict(key=key + '_bgv'",
        "        if dmsh_entry.layer_out(analysis)",
        "        meta = dict(plan['reader_fields'])\n",
    )?;
    section(
        script,
        "        if j.get('tf'):\n            full +=",
        "        save('_bgv'",
        r#"        if plan['feedback']:
            full += vs_tf(analysis, j['tf'], geometry=True)
            meta.update(plan['feedback'])
"#,
    )?;
    section(
        script,
        "            refl = {'key': key + '_b', 'route': 'B'",
        "            write_refl(key, refl)",
        r#"            refl = dict(_feo_shader('compile_stages', 'slice', key=key, chain=CHAIN, origin=f'{name}#{k}', pc=pc_of[key]))
            refl['gs_slice'] = s
"#,
    )?;
    section(
        script,
        "            selected = _finish_rewrite(r.stdout, passes)",
        "        except ValueError as e: return 'geometry MSL failed'",
        "            selected = _finish_rewrite(r.stdout, passes)[0]\n",
    )?;
    section(
        script,
        "    if plan['single_lane']:",
        "    src, _, failure = _finish_rewrite",
        r#"    spv = os.path.join(w, key + '.spv')
    for attempt in range(2):
        if plan['single_lane']: spv_single_lane(spv)
        r = cross_msl(spv, msl)
        if r.returncode: return 'MSL failed', r.stderr.strip()[:160], None
        with open(msl) as stream: src = stream.read()
        if attempt or plan['libraries'] != 'vertex': break
        extra = {l:t for l,t in dmsh_entry.int_inputs(src).items() if l not in j['attr']}
        if not extra: break
        j['attr'].update(extra)
        jp = os.path.join(w, f'job1_{key}.json')
        with open(jp, 'w') as stream: json.dump([j], stream)
        rx = dmsh_pch.spawn_run([XLATE, jp, w], capture_output=True, text=True)
        if rx.returncode or not os.path.exists(spv):
            return 'translation failed', ('integer-input retranslation: ' + rx.stderr.strip())[:160], None
"#,
    )?;
    section(
        script,
        "    updates, read_only, after = _feo_shader(",
        "    try: binds = dmsh_reflect.reflect(key, plan",
        r#"    updates, read_only, after = _feo_shader('compile_stages', 'resources', shader=j['stage'], fixed=fixed,
        cbufs=res['cbufs'], sbufs=res['sbufs'], pool=abi.GMEM_MAP_CB_SLOT)
    for index, size in updates: res['cbufs'][index]['fixed'] = size
    src = dmsh_wide.constant_reads(src, set(read_only), dmsh_chain.storage_constant_mode())
    src, facts, failure = _finish_rewrite(src, after + plan['post'], plan['stage'], key, j, spv)
    if failure: return failure
    tess, spill, loop_sites = facts.get('tess'), facts.get('tg_spill', 0), facts.get('loop_sites', [])
    domain = j['stage'] == 'ds' and bool(tess and 'unsupported' not in tess)
    full = src
    pad, lay, discard, viewport_mask = [], None, False, False
    fu, early, early_src = None, None, ''
    if plan['libraries'] == 'vertex':
        if PAIRS.get(key): src, pad = vs_pad(key, src)
        try: src, unculled = dmsh_entry.vs_viewport_mask(src)
        except ValueError as error: return 'vertex viewport mask failed', str(error), None
        viewport_mask = src != unculled
        capture = dmsh_geometry.capture(unculled)
        src, full = dmsh_entry.vs_depth(src)
        layer_source = dmsh_entry.vs_depth(unculled)[1] if viewport_mask else full
        plain = full + capture
        discard = dmsh_entry.vs_writes(src, dmsh_reflect.reflect(key, 'vs', src, res))
        if discard: plain += dmsh_entry.vs_discard(unculled)
        if j.get('tf'): plain += vs_tf(unculled, j['tf'])
        full, lay = dmsh_entry.vs_layer_entry(plain, layer_source)
    elif domain:
        capture = dmsh_geometry.capture(src)
        src, full = dmsh_entry.vs_depth(src)
        full += capture
    elif plan['libraries'] == 'pixel':
        if j.get('early_killer') and dmsh_reflect.fragment_stores(src):
            e = dmsh_side.entry(src, 'main0')
            if e and not e['attr']:
                src = src[:e['start']] + '[[early_fragment_tests]] ' + src[e['start']:]
                del j['early_killer']
                j['early_fragment_tests'] = True
        full = plain = src
        fu = dmsh_entry.fs_uint(src)
        early = dmsh_reflect.pool_early_variant(src) or (j.get('early_killer') and '[[early_fragment_tests]]' not in src and 'read_only')
        shared = dmsh_side.shared_body(src) if fu or early else None
        if shared and early:
            e = dmsh_side.entry(src, 'main0')
            if e and not e['attr']:
                early_src = dmsh_side.calling({**e, 'attr': '[[early_fragment_tests]] '}, 'main0_early', e['ret'], 'return out;')
        if shared and (fu or early_src): full = shared + (fu or '') + early_src
        else: fu = None
"#,
    )?;
    section(
        script,
        "    lost = []\n    while True:",
        "    clone(msl, os.path.join(stage_dir('mac')",
        r#"    lost = []
    while True:
        with open(msl, 'w') as stream: stream.write(full)
        side, cut_targets = {}, set()
        try:
            if plan['libraries'] == 'pixel': side = ps_libraries(key, msl, full, binds)
            elif plan['libraries'] == 'vertex': side, cut_targets = vs_libraries(key, msl, full)
            else:
                for t in plan['targets']: MTL.compile(t, msl, os.path.join(stage_dir(t), key + '_b.metallib'))
            break
        except subprocess.CalledProcessError as error:
            lost = _feo_shader('finish', 'retry', layer=bool(lay), typed=bool(fu), early=bool(early_src))
            if not lost: return 'metal failed', str(error)[:160], None
            full, lay, fu, early_src = plain, None, None, ''
"#,
    )?;
    section(
        script,
        "        domain=bool(tess",
        " viewport=viewport_mask,",
        "        domain=domain,",
    )?;
    section(
        script,
        "        blend=bool(blend0),",
        " lost=lost,",
        "        blend=bool(facts.get('blend_zero')),",
    )?;
    Ok(())
}
