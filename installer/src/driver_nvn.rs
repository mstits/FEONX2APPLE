//! Install after the Mac chain and in-process library adapters. Live seed
//! callbacks, the shader-store close and compiler lifetime stay in Python.
use anyhow::{Context, Result, ensure};

const PRUNE: &str = r#"def _nvn_plan(op, **facts):
    return _driver_plan('nvn', op=op, **facts)


def _prune_mac_shaders(mode, sh, chain):
    try:
        result = dict(report=json.loads(_feo_pack('shader-cache', mode, sh, chain, BUILD_STARTED or obsolete_stamp())))
    except (BuildError, OSError, ValueError, TypeError) as e:
        result = dict(error=str(e))
    lines, names, removed = _nvn_plan('prune', sh=sh, obsolete=OBSOLETE, **result)
    for line in lines: say(line)
    return names, removed


"#;

const BUILD: &str = r#"def build_shaders(py, repo, sh, xlate, env, logs, g, pkg_key=None, mac=True, seen=None, pull=None, seed_dir=None, prefill_sources=None, from_seed=False):
    job = _nvn_plan('start', mac=bool(mac), sh=sh, repo=repo, logs=logs, keyed=bool(pkg_key))
    PROG.stage(job['stage'])
    chain = chain_of(repo)
    cache, pkg, log = (Path(job[k]) for k in ('cache','pkg','log'))
    if job['fold']: shader_cache.Store(cache, say).close()
    old = _nvn_plan('cache', sh=sh, fold=job['fold'])
    shader_cache.adopt(Path(old), shader_cache.chain_file(cache, chain), say)
    key = None
    if job['check']:
        PROG.set(step=job['check'])
        tables = [side_table(g, pkg, n) for n in SPLIT_SIDE_TABLES]
        key = fingerprint(pkg_key, ('files', chain_files(repo)), translator_key(xlate), shader_profile_key(py, repo, env, g), ('files', tables),
                          *toolchain(repo, env), {k:env.get(k) for k in job['options']}, *((seen,) if seen else ()), env=env)
    plan = _library_call('nvn', sh=sh, chain=chain, key=key, partial=bool(seen), xlate=xlate, other_metal=bool(ALLOW_OTHER_METAL))
    out, libs = Path(plan['out']), Path(plan['lib'])
    state = dict(partial=bool(seen), present=plan['present'], note=plan['note'], ready=False, key=key,
                 stamp=plan['stamp'], lib=libs, out=out, progress=plan['env']['DMSH_PROGRESS'])
    phase = 'inspect'
    while phase:
        phase, actions = _nvn_plan('advance', phase=phase, **state)
        for op, value in actions:
            if op == 'seed':
                state['note'] = _seed_hooks.seed_shader_reuse_note(py, repo, sh, env, g, chain, libs, mac, state['note'], seed_dir, from_seed)
            elif op == 'tables':
                state['ready'] = bool(chain_tables(py, repo, sh, env, logs, g, chain, *((seed_dir,) if seed_dir is not None else ())))
            elif op == 'remove': rmtree(Path(value))
            elif op == 'watch':
                benv = dict(env, **plan['env'])
                benv.pop('IOSOUT', None)
                with contextlib.suppress(Exception): PROG.watch(ShaderWatch(Path(value)))
            elif op == 'diagnostics':
                stale = None
                with contextlib.suppress(Exception): stale = stale_shaders(py, repo, env, [cache], chain, g)
                if stale:
                    event, message = _nvn_plan('stale', stale=stale)
                    PROG.event('shaders_stale', **event)
                    say(message)
                if g.table('shader_seen.tsv').is_file():
                    sizes = _shader_selection('sizes', g.table('shader_map.tsv'), g.table('shader_seen.tsv'))
                    say(_nvn_plan('sizes', sizes=sizes))
            elif op == 'compile':
                prefill_tmp = None
                try:
                    prefill_tmp = _seed_hooks.prepare_shader_prefill(sh, None, env, benv, g, chain, mac, False, seen, from_seed, seed_dir, prefill_sources)
                    if value: shader_lib.remove_image(Path(value))
                    run([py, Path(job['compiler']), pkg, out, *(seen or ())], log, env=benv)
                finally:
                    PROG.watch(None)
                    if prefill_tmp is not None: rmtree(prefill_tmp)
            elif op == 'report':
                messages, state['note'], state['summary'] = _library_call('nvn_result', lib=libs, log=log)
                for message in messages: say(message)
            elif op == 'regressions':
                PROG.set(step=value)
                shader_regressions(py, repo, cache, chain, logs)
            elif op == 'step': PROG.set(step=value)
            elif op == 'compact':
                prune_stale_chains(sh, chain)
                prune_shader_cache(sh, chain)
                pack_libraries(sh, chain)
            elif op == 'end': PROG.end(value)
            else: raise BuildError(f'Unexpected Mac shader operation {op}')
    return out


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (first, after, expected, body) in [
        (
            "def _prune_mac_shaders(",
            "def prune_stale_chains(",
            "fee475528897aa3ae5c6c2e533c36856186df2d655dfc9a24145e36691f306a9",
            PRUNE,
        ),
        (
            "def build_shaders(",
            "def shader_cache_note(",
            "a2c1dfe5bef4c19b9f2bca6ebbc1e445e30566e9bdedfce1ec1a080498113e2b",
            BUILD,
        ),
    ] {
        let start = driver
            .find(first)
            .with_context(|| format!("Missing Mac shader hook {first}"))?;
        let end = start
            + driver[start..]
                .find(after)
                .with_context(|| format!("Missing Mac shader boundary {after}"))?;
        ensure!(
            crate::hash(&driver.as_bytes()[start..end]) == expected,
            "Changed Mac shader driver at {first}"
        );
        driver.replace_range(start..end, body);
    }
    let digest = crate::hash(include_bytes!("../../packer/src/driver_nvn.rs"));
    driver.push_str(&format!("\n# Rust Mac NVN driver {digest}\n"));
    Ok(())
}
