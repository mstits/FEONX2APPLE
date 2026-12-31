//! The worker owns the Metal cache, file lifetime and shader generators.
//! The in-process planner selects variants, groups and partner dependencies.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt_abi(abi: &mut String) -> Result<()> {
    let anchor = "    return transform\n";
    ensure!(
        abi.matches(anchor).count() == 1,
        "Missing shader bridge return"
    );
    let at = abi.find(anchor).context("Missing shader bridge")?;
    abi.insert_str(at, r#"    lib.feo_shader_groups.argtypes = buf + buf
    lib.feo_shader_groups.restype = ctypes.c_void_p

    def groups(action, source, **fields):
        data = source.encode() if isinstance(source, str) else bytes(source)
        request = json.dumps((action,fields), ensure_ascii=False, allow_nan=False, separators=(',',':')).encode()
        raw = lib.feo_shader_groups(data, len(data), request, len(request))
        if not raw: raise RuntimeError('Rust shader grouping failed')
        try:
            success, value = json.loads(ctypes.string_at(raw))
        finally:
            lib.feo_shader_free(raw)
        if not success:
            data.decode()  # retain the worker's UnicodeDecodeError for damaged cached inputs
            raise ValueError(value)
        return value

    transform.groups = groups

"#);
    Ok(())
}

fn replace(script: &mut String, start: &str, end: &str, replacement: &str) -> Result<()> {
    ensure!(
        script.matches(start).count() == 1 && script.matches(end).count() == 1,
        "Missing or ambiguous shader grouping boundary {start}"
    );
    let begin = script.find(start).context("Missing shader grouping pass")?;
    let size = script[begin..]
        .find(end)
        .context("Missing shader grouping boundary")?;
    script.replace_range(begin..begin + size, replacement);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    replace(
        script,
        "def pull_finish(",
        "pc_of, loc, RT_KEYS =",
        r#"def _group_targets():
    return [t for t in TARGETS if stage_dir(t)]

def _group_drop(key, targets, suffixes):
    for t in targets:
        for suffix in suffixes:
            try: os.unlink(os.path.join(stage_dir(t), key + suffix + '.metallib'))
            except FileNotFoundError: pass

def _group_compile(key, msl, sources, job):
    targets, name, suffix, outputs, cuts = job
    path = msl if name is None else os.path.join(w, key + suffix + '.metal')
    if name is not None:
        with open(path, 'w') as stream: stream.write(sources[name])
    groups = list(map(set, cuts)) if cuts is not None else None
    try:
        for target in targets:
            libs = [os.path.join(stage_dir(target), key + s + '.metallib') for s in outputs]
            if groups is None: MTL.compile(target, path, libs[0])
            else: MTL.compile_split(target, path, libs, lambda lib: dmsh_side.cut(lib, *groups))
    finally:
        if name is not None:
            try: os.unlink(path)
            except FileNotFoundError: pass

def _group_stats(rows):
    stats = dict(pull=PULL_STATS, vin=VIN_STATS, bias=BC_STATS, side=SIDE_STATS, fetch=BF_STATS)
    for kind, field, count in rows: stats[kind][field] += count

def vs_libraries(key, msl, full):
    pv, info = dmsh_pull.variant(full)
    vv, shadows = dmsh_vin.variant(full)
    combine, pull, shadow = _feo_shader.groups('shape', full, pull=bool(pv), info=info, shadow=bool(vv))
    whole = rest = why = None
    if combine:
        try:
            vu = vv if shadow else None
            whole = dmsh_side.vs_unit(full, pv if pull else None, vu, with_bias=True)
            if pull and (shadow or whole[3]): rest = dmsh_side.vs_unit(full, None, vu, with_bias=True)
        except (subprocess.CalledProcessError, ValueError) as e: why = str(e)[:120]
    plan = _feo_shader('groups', 'vertex', targets=_group_targets(), ios_pull=IOS_PULL, pull=pull,
        shadow=shadow, shadows=shadows, info=info, has_pull=bool(pv), has_vin=bool(vv),
        whole=whole and whole[1:], rest=rest and rest[1:])
    sources = dict(pull=pv, vin=vv, whole=whole and whole[0], rest=rest and rest[0])
    refl, cuts, standalone = {}, set(), plan['standalone']
    if combine and why is None:
        try:
            for job in plan['jobs']: _group_compile(key, msl, sources, job)
        except (subprocess.CalledProcessError, ValueError) as e: why = str(e)[:120]
        else:
            _group_stats(plan['stats'])
            cuts.update(plan['cuts'])
            standalone = standalone[:plan['separate']]
            for field in plan['fields']:
                if field == 'pull': refl[field] = {k:v for k,v in {**info, **whole[1]}.items() if v is not None}
                elif field == 'vin': refl[field] = dict(entry='main0', entry_z='main0_z') | whole[2] | dict(shadow=shadows)
                else: refl[field] = whole[3]
    if not combine or why is not None:
        for job in plan['fallback']:
            _group_drop(key, job[0], ['_bd'])
            _group_compile(key, msl, sources, job)
        if why:
            PULL_STATS['unit failed'] += 1
            print(f'[RED] {key}: its libraries do not build from one compile ({why}): each is compiled from its own source', flush=True)
    dirs = ['mac', 'ios'] if IOSOUT else ['mac']
    for item in standalone:
        name, warning = item['name'], item['warning']
        kind, fallback = ('shadow-input', 'its integer inputs keep the CPU conversion') if name == 'vin' else ('pulling', "its pipelines are always built for the draw's vertex layout")
        _group_stats(item['before'])
        if item['job'] is not None:
            try: _group_compile(key, msl, sources, item['job'])
            except subprocess.CalledProcessError as e:
                _group_stats([(name, 'failed', 1)])
                print(f'[RED] {key}: the {kind} library does not compile ({str(e)[:120]}): {fallback}', flush=True)
            else:
                _group_stats(item['after'])
                refl[name] = dict(entry='main0', entry_z='main0_z', shadow=shadows) if name == 'vin' else {k:v for k,v in info.items() if v is not None}
                continue
        elif warning is not None:
            print(f'[RED] {key}: no {kind} library ({warning}): {fallback}', flush=True)
        _group_drop(key, dirs, [item['suffix']])
    return {k:refl[k] for k in ('pull','vin','bias_depth') if k in refl}, cuts

def ps_libraries(key, msl, full, bindings):
    src, info = dmsh_side.unit(full)
    folded, fetch = dmsh_fetch.fold(src or full, bindings, om_only_ok=key in BF_WANT)
    plan = _feo_shader.groups('pixel', full, targets=_group_targets(), side=info if src else None,
                              folded=bool(folded), fetch=bool(fetch))
    targets, sources = plan['targets'], dict(side=src or full, folded=folded)
    refl = {}
    for attempt in plan['attempts']:
        try: _group_compile(key, msl, sources, attempt['job'])
        except (subprocess.CalledProcessError, ValueError) as e:
            if attempt['failure'] == 'fetch':
                BF_STATS['failed'] += 1
                print(f'[RED] {key}: the readable-tile version does not build ({str(e)[:120]}): its draws go without the tile read', flush=True)
            else:
                SIDE_STATS['failed'] += 1
                print(f'[RED] {key}: the side library (alpha test, logic operation, typed outputs) does not build ({str(e)[:120]}): its draws go without the alpha test and logic operation, its typed outputs come from <key>_b', flush=True)
            continue
        _group_drop(key, targets, attempt['drop'])
        _group_stats(attempt['stats'])
        for field in attempt['fields']:
            refl[field] = fetch if field == 'fetch' else True if field == 'entry_u_side' else {'entries':info[field]}
        break
    else:
        SIDE_STATS['not generated'] += plan['skip']
        _group_drop(key, targets, plan['drop'])
        _group_compile(key, msl, sources, plan['plain'])
    try: pv, locs = dmsh_rewrite.per_vertex_prim(full) if plan['per_vertex'] else (None, [])
    except ValueError as e:
        PV_STATS['failed'] += 1
        print(f'[RED] {key}: pre-Apple10 per-vertex side library rewrite failed ({str(e)[:120]})', flush=True)
        pv = None
    if pv:
        refl['per_vertex'] = locs
        try: _group_compile(key, msl, dict(pv=pv), plan['per_vertex'])
        except subprocess.CalledProcessError as e:
            PV_STATS['failed'] += 1
            print(f'[RED] {key}: pre-Apple10 per-vertex side library (<key>_bpv) does not build ({str(e)[:120]})', flush=True)
        else:
            PV_STATS['generated'] += 1
            refl['per_vertex_lib'] = True
            return refl
    _group_drop(key, targets, ['_bpv'])
    return refl

"#,
    )?;
    replace(
        script,
        "def partner_inputs(",
        "def gs_slice(",
        r#"def partner_inputs(key):
    want = set()
    for ps in PAIRS.get(key, ()):
        data = output('mac', ps + '_b.metal')
        if data is not None: want.update(_feo_shader.groups('locations', data))
    return want

def partner_reads(key):
    partners = []
    for ps in PAIRS.get(key, ()):
        got = {}
        if ps in loc:
            rec = rec_of(ps)[1]
            ci = rec.find(bytes.fromhex('34127698'), 0x38)
            code = rec[0x38:ci]
            got = _feo_shader.reads(code[:0x80] if dmsh_ampere.is_nvn2(rec[ci:]) else code[0x30:0x80])
        data = output('mac', ps + '_b.metal')
        declared = _feo_shader.groups('locations', data) if data is not None else []
        partners.append((list(got.items()), declared))
    rows = _feo_shader('groups', 'reads', partners=partners)
    return None if rows is None else dict(rows)

def vs_pad(key, src):
    want = partner_inputs(key)
    result = _feo_shader.groups('pad', src, want=list(want)) if want else None
    return (src, []) if result is None else tuple(result)

"#,
    )
}
