//! Keep the driver's live profile, merged library view, subprocess and seed
//! callbacks. The pinned chain table list is also used by profile_files.
use anyhow::{Context, Result, ensure};

const HEADER: &str = r#"def _chain_plan(op, **facts):
    return _driver_plan('chain', op=op, **facts)


def _chain_probe(py, repo, env, inputs=False):
    tool = str(repo / 'dm/gfx/tools/dmsh_chain.py')
    args = [tool, '--inputs'] if inputs else ['-I', '-S', '-B', tool]
    r = subprocess.run([str(py), *args], env=env, capture_output=True, text=True)
    return dict(code=r.returncode, stdout=r.stdout, stderr=getattr(r, 'stderr', ''))


def chain_of(repo):
    return _chain_plan('version', header=repo / CHAIN_H)


def chain_header(py, repo, env, logs):
    _chain_plan('verify', header=repo / CHAIN_H, probe=_chain_probe(py, repo, env))


"#;

const TABLES: &str = r#"def lib_head(lib):
    return _chain_plan('stamp', name=shader_lib.name_of(lib), inputs=shader_lib.read_stamp(lib).get('inputs'))


def chain_tables(py, repo, sh, env, logs, g, chain, seed_dir=None):
    lib = Path(_chain_plan('library', sh=sh, chain=chain)['path'])
    want = lib_head(lib)
    if want is None: return False
    for name, tool, step in CHAIN_TABLES:
        p = g.table(name)
        job = _chain_plan('table', path=p, want=want, name=name, tool=tool, step=step)
        if job is not None:
            PROG.set(step=job['step'])
            run([py, repo / job['tool'], lib, p], logs / job['log'], env=dict(env, DMSH_TABLE_MEMO=str(lib.parent)))
            say(job['message'])
        _seed_hooks.stage_chain_table(sh, p)
    return True


"#;

const CACHE: &str = r#"def shader_profile_key(py, repo, env, g):
    kind, value = _chain_plan('profile', probe=_chain_probe(py, repo, env, inputs=True))
    if kind == 'files':
        say(value)
        return (kind, profile_files(g) + [repo / PROFILE_LOADER])
    return (kind, g.id, value)


def stale_shaders(py, repo, env, lib_dirs, chain, g):
    old, stamps = _shader_selection('stale', chain, *lib_dirs)
    reason = _chain_plan('stale', chain=chain, old=old, stamps=stamps)
    if reason == 'probe':
        reason = _chain_plan('stale', chain=chain, old=old, stamps=stamps, probe=_chain_probe(py, repo, env, inputs=True))
    if reason is None: return None
    return tuple(_chain_plan('schedule', reason=reason, targets=len(lib_dirs),
                             base=_shader_selection('sizes', g.table('shader_map.tsv'))))


def pack_libraries(sh, chain):
    job = _chain_plan('library', sh=sh, chain=chain)
    last = 0.0
    def on_progress(done, total, size):
        nonlocal last
        now = time.monotonic()
        if done and done < total and now - last < job['interval']: return
        last = now
        PROG.set(step=job['step'], done=done, total=total, unit=job['unit'], note=amount(size, 'B') if size else '')
    shader_lib.pack(Path(job['path']), say, on_progress=on_progress)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (first, last, required, body) in [
        (
            "def chain_of(repo):",
            "def chain_header(py, repo, env, logs):",
            "str(py), '-I', '-S', '-B', str(repo / 'dm/gfx/tools/dmsh_chain.py')",
            HEADER,
        ),
        (
            "def lib_head(lib):",
            "def chain_tables(py, repo, sh, env, logs, g, chain, seed_dir=None):",
            "if not want: return False",
            TABLES,
        ),
        (
            "def shader_profile_key(",
            "def pack_libraries(sh, chain):",
            "_shader_selection('stale', chain, *lib_dirs)",
            CACHE,
        ),
    ] {
        let mut hits = driver.match_indices(first);
        let (i, _) = hits
            .next()
            .with_context(|| format!("Missing chain hook {first}"))?;
        ensure!(hits.next().is_none(), "Ambiguous chain hook {first}");
        let end = i + driver[i..]
            .find(last)
            .with_context(|| format!("Missing chain function {last}"))?;
        let j = end
            + driver[end..]
                .find("\n\n\n")
                .with_context(|| format!("Missing end of {last}"))?
            + 3;
        ensure!(
            driver[i..j].contains(required),
            "Missing Mac chain adaptation at {first}"
        );
        driver.replace_range(i..j, body);
    }
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_chain.rs"));
    driver.push_str(&format!("\n# Rust driver chain {stamp}\n"));
    Ok(())
}
