//! Applied after Mac-only and shader-selection adaptations to the pinned
//! build driver. Keep Python callbacks for seed repair and grouped processes.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"@contextlib.contextmanager
def _split_stage():
    try:
        proc = subprocess.Popen([_FEO_PACK, 'driver-lib'], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                encoding='utf-8', errors='replace')
    except OSError as error: raise BuildError(str(error)) from error
    with proc:
        def ask(op, **fields):
            try:
                proc.stdin.write(json.dumps(dict(op=op, **fields), default=os.fspath, separators=(',', ':')) + '\n')
                proc.stdin.flush()
                reply = json.loads(proc.stdout.readline())
                if 'error' in reply: raise BuildError(reply['error'])
                return reply['value']
            except (OSError, ValueError, KeyError, TypeError) as error:
                raise BuildError(f'Invalid shader driver response ({op}): {error}') from error
        yield ask
    if proc.returncode: raise BuildError(f'Shader driver exited with code {proc.returncode}')


def _split_call(op, **fields):
    with _split_stage() as ask: return ask(op, **fields)


def _library_call(op, **fields):
    return _driver_plan('library', job=dict(op=op, **fields))[0]


@contextlib.contextmanager
def _library_stage():
    # Only PSO lines carry counters. Other requests, including asynchronous
    # progress polls, are independent and never need a shared lock.
    counters = {}
    def ask(op, **fields):
        nonlocal counters
        if op != 'pso_line': return _library_call(op, **fields)
        report, counters = _driver_plan('library', job=dict(op=op, **fields), counters=counters)
        return report
    yield ask


class ShaderWatch:
    def __init__(self, path, ask=_library_call): self.path, self.ask = path, ask
    def __call__(self): return self.ask('watch', path=self.path)


"#;

const NVN: &str = r#"    key = None
    if pkg_key:
        PROG.set(step='checking the inputs')
        tables = [side_table(g, sh / 'pkg', n) for n in SPLIT_SIDE_TABLES]
        key = fingerprint(pkg_key, ('files', chain_files(repo)), translator_key(xlate), shader_profile_key(py, repo, env, g), ('files', tables),
                          *toolchain(repo, env), {k: env.get(k) for k in ('XLATE_DEBUG', 'XLATE_REDUCED')}, *((seen,) if seen else ()), env=env)
    plan = ask('nvn', sh=sh, chain=chain, key=key, partial=bool(seen), xlate=xlate, other_metal=bool(ALLOW_OTHER_METAL))
    out, libs, kmac = (Path(plan[k]) for k in ('out','lib','stamp'))
    def tables_ready():
        return seen or chain_tables(py, repo, sh, env, logs, g, chain, *((seed_dir,) if seed_dir is not None else ()))
    def compact():
        prune_stale_chains(sh, chain); prune_shader_cache(sh, chain); pack_libraries(sh, chain)
    if plan['present']:
        note = plan['note']
        if not seen:
            note = _seed_hooks.seed_shader_reuse_note(py, repo, sh, env, g, chain, libs, mac, note, seed_dir, from_seed)
        if note is not None and tables_ready():
            if key and not kmac.is_file():
                with contextlib.suppress(OSError): kmac.write_text(f'{key}\n{note}\n')
            if not seen: compact()
            PROG.end(f'{note}, reused (inputs unchanged)')
            return out
    rmtree(kmac)
    if seen: rmtree(out)
    benv = dict(env, **plan['env'])
    benv.pop('IOSOUT', None)
    prog = Path(benv['DMSH_PROGRESS']); rmtree(prog)
    with contextlib.suppress(Exception): PROG.watch(ShaderWatch(prog, ask))
"#;

const NVN_RESULT: &str = r#"    if not tables_ready():
        raise BuildError(f'no stamped Mac shader outputs in {libs} (inputs.tsv): dmsh_build.py did not finish a full build')
    messages, note, summary = ask('nvn_result', lib=libs, log=log)
    for message in messages: say(message)
    if not seen:
        PROG.set(step='checking for regressions')
        shader_regressions(py, repo, cache, chain, logs)
    # Only publish a reuse key after the regression gate has passed.
    if key: kmac.write_text(f'{key}\n{note}\n')
    if not seen:
        PROG.set(step='pruning old libraries and cache entries')
        compact()
        rmtree(sh / 'partial')
    PROG.end(summary)
    return out


def shader_cache_note(log):
    return _library_call('cache_note', log=log)


"#;

const LAYER: &str = r#"    out = mac_out or sh
    fields = dict(api=api, name=name, out=out, key=key, from_seed=bool(from_seed), root=roots[0] if roots else None, logs=logs)
    with _library_stage() as ask:
        stamp, log, note = ask('layer', input=fields, finish=False)
        stamp, log = Path(stamp), Path(log)
        if note is not None:
            if key and not stamp.is_file():
                with contextlib.suppress(OSError): stamp.write_text(f'{key}\n{note}\n')
            PROG.end(f'{note}, reused (inputs unchanged)')
            return out
        PROG.set(step='translating')
        rmtree(stamp); rmtree(out / api)
        run([py, repo / f'dm/gfx/tools/{api}_shaders.py', *roots, out, *options], log, env=dict(env, TMPDIR=env['WORK']))
        note = ask('layer', input=fields, finish=True)
        if key: stamp.write_text(f'{key}\n{note}\n')
        PROG.end(note)
        return out


"#;

const PREBUILD: &str = r#"    if gfx == 'nvn':
        with _library_stage() as ask:
            plan = ask('prebuild', work=work, pairs=g.table('shader_pairs.tsv'), supplemental=g.table('pso_pairs.tsv'),
                       zero=g.get('depth_mode', 'gl') == 'zero')
            if plan:
                split, flags = plan
                if split: renv['DM_PSO_PAIRS'] = Path(split)
                PROG.add(1); PROG.stage('Pipeline prebuild', step='building')
                penv = run_saves.cloud_off({**env, **{k:str(v) for k,v in renv.items()}, **flags})
                def prebuild_line(line):
                    if report := ask('prebuild_line', line=line): PROG.set(**report)
                run([host], logs / 'pso_prebuild.log', env=penv, cwd=rd, on_line=prebuild_line)
                PROG.end()
"#;

const ARCHIVE: &str = r#"def has_mtl4a(pso):
    return _library_call('archive', out=pso)[0]


def mac_pso(py, repo, work, lib, g, gpus, env, logs, host=None):
    with _library_stage() as ask:
        if not ask('gpus', gpus=gpus or ''):
            say('pipeline archive: none (--gpu none): the app builds the pipeline bases on its first start')
            return None
        try: here = mac_gpu_arch(work, env, logs)
        except BuildError:
            if not gpus: raise
            here = None
        arch, out, args, warning = ask('pso', gpus=gpus or '', here=here, game=g.id, work=work, lib=lib,
                                      pairs=g.table('shader_pairs.tsv'), supplemental=g.table('pso_pairs.tsv'), host=host or None)
        if warning: say(warning)
        PROG.add(1); PROG.stage('Pipeline archive', step=f'{arch} (metal-tt, minutes when its inputs changed)')
        out, log = Path(out), logs / 'pso_offline_mac.log'
        def pso_line(line):
            if line.startswith('[RED]'): say(line)
            elif report := ask('pso_line', line=line): PROG.set(**report)
        if run([py, repo / 'dm/gfx/tools/pso_offline.py', *args], log, env=env, fatal=False, on_line=pso_line):
            shutil.rmtree(out, ignore_errors=True)
            PROG.end('failed, the app is packed without one', warn=True)
            say(f'[RED] pipeline archive: pso_offline.py failed (see {log}); the app is packed without one and builds its pipeline bases on its first start (--gpu none skips this step)')
            return None
        _, size = ask('archive', out=out)
        if size is None:
            PROG.end('no archive to bundle')
            say('pipeline archive: none (no shader pair, compute shader, or prewarm pipeline to bundle): the app builds what it needs on its first start')
            return None
        PROG.end(f'{arch}, {size}')
        return out


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (begin, end, body) in [
        ("class ShaderWatch:", "def spirv_cross(", BRIDGE),
        (
            "    out = sh / 'partial' if seen else cache",
            "    try: stale = None if seen",
            NVN,
        ),
        (
            "    if not seen and not chain_tables(py, repo, sh,",
            "def check_metal(",
            NVN_RESULT,
        ),
        ("    out = mac_out = mac_out or sh", "EMPTY_SHA256 =", LAYER),
        ("class PsoLines:", "def env_file_pairs(", ""),
        (
            "    if gfx == 'nvn' and g.table('shader_pairs.tsv').is_file():",
            "    if partial: renv['DM_NVN_MISSING_KEYS']",
            PREBUILD,
        ),
        ("def has_mtl4a(", "def mac_app_name(", ARCHIVE),
    ] {
        ensure!(
            driver.matches(begin).count() == 1,
            "Unexpected Mac shader driver marker {begin}"
        );
        let i = driver.find(begin).unwrap();
        let j = i + driver[i..]
            .find(end)
            .with_context(|| format!("Missing Mac shader driver boundary {end}"))?;
        driver.replace_range(i..j, body);
    }
    // Scope the plan, progress polls and completion as one stage.
    let start = driver.find(NVN).context("Missing shader plan")?;
    let end = start
        + driver[start..]
            .find("def shader_cache_note(")
            .context("Missing shader plan end")?;
    let mut scoped = String::from("    with _library_stage() as ask:\n");
    for line in driver[start..end].lines() {
        if !line.is_empty() {
            scoped.push_str("    ");
        }
        scoped.push_str(line);
        scoped.push('\n');
    }
    driver.replace_range(start..end, &scoped);
    let index = crate::hash(include_bytes!("../../packer/src/image_index.rs"));
    driver.push_str(&format!("\n# Rust image index {index}\n"));
    let digest = crate::hash(include_bytes!("../../packer/src/driver_lib.rs"));
    driver.push_str(&format!("\n# Rust shader driver {digest}\n"));
    Ok(())
}
