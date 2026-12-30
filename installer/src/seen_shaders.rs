//! Bind the driver's shader selection and regression checks to the Mac packer.
//! The common partial build sends all paths through a single process.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "def shader_keys(",
            "class ShaderWatch:",
            r#"def _shader_selection(mode, *args):
    return json.loads(_feo_pack('seen-shaders', mode, *args))


def shader_keys(g, source_prefix=''):
    return set(_shader_selection('map', g.table('shader_map.tsv'), source_prefix))


def seen_listed(g):
    return set(_shader_selection('listed', g.table('shader_seen.tsv')))


def _seen_paths(work, app, index):
    return tuple(map(Path, _shader_selection('paths', work, Path.home(), f'{app:016X}')[index]))


def seen_logs(work, app): return _seen_paths(work, app, 0)
def seen_lists(work, app): return _seen_paths(work, app, 1)


def seen_keys(g, sh, logs, lists=(), *, work=None, app=None):
    mode, paths = ('merge', [str(len(logs)), *logs, *lists]) if work is None else ('partial', [work, Path.home(), f'{app:016X}'])
    profile = g.table('shader_seen.tsv')
    keys, known, listed, used, extra, new, new_mods = _shader_selection(mode, g.table('shader_map.tsv'), profile, sh, *paths)
    if not keys: raise BuildError(f'none of the {listed:,} shaders in {profile} is in this version\'s shader map: build the whole map, without --seen-shaders')
    say(f'partial shader library: {len(keys):,} of {known:,} shaders ({used:,} from the profile\'s playtests' + (f', {extra:,} that earlier runs reported missing' if extra else '')
        + (f', {new:,} from gameplay captures' if new else '')
        + (f', {new_mods:,} from mods' if new_mods else '')
        + '); the rest will not draw, so areas the list does not cover draw incomplete until this script runs again')
    return keys


"#,
        ),
        (
            "def stale_shaders(",
            "def pack_libraries(",
            r#"def stale_shaders(py, repo, env, lib_dirs, chain, g):
    def scheduled(): return _shader_selection('sizes', g.table('shader_map.tsv')) * len(lib_dirs)
    old, stamps = _shader_selection('stale', chain, *lib_dirs)
    if old: return ('chain', ', '.join(old), f'b-{chain}', scheduled())
    if not stamps: return None
    r = subprocess.run([str(py), str(repo / 'dm/gfx/tools/dmsh_chain.py'), '--inputs'], env=env, capture_output=True, text=True)
    if r.returncode or not r.stdout.split(): return None
    new = r.stdout.split()[-1]
    for stamp in stamps:
        if stamp and stamp.split()[-1] != new: return ('inputs', stamp.split()[-1], new, scheduled())
    return None


"#,
        ),
        (
            "def shader_regressions(",
            "    if ALLOW_SHADER_REGRESSIONS: say(",
            r#"def shader_regressions(py, repo, lib_dir, chain, logs):
    result = _shader_selection('regressions', lib_dir, chain, logs)
    if not result: return
    previous, count, preview = result
    log = logs / 'shader_regressions.log'
    msg = f'{count} shaders that translated in {previous} fail in b-{chain}: a change to the translation chain broke them'
    PROG.say(preview + (f'\n... {count - 10} more in {log}' if count > 10 else ''))
"#,
        ),
    ] {
        let i = driver
            .find(start)
            .context("Missing shader selection helper")?;
        let j = i + driver[i..]
            .find(end)
            .context("Missing shader selection boundary")?;
        driver.replace_range(i..j, body);
    }
    for (old, new) in [
        (
            "seen_keys(g, sh, seen_logs(work, app), seen_lists(work, app))",
            "seen_keys(g, sh, (), work=work, app=app)",
        ),
        (
            "        say(f'building the whole shader map, {len(shader_keys(g)):,} shaders: hours for a large one the first time. --seen-shaders builds only the {len(seen_listed(g)):,}",
            "        total, listed = _shader_selection('sizes', g.table('shader_map.tsv'), g.table('shader_seen.tsv'))\n        say(f'building the whole shader map, {total:,} shaders: hours for a large one the first time. --seen-shaders builds only the {listed:,}",
        ),
    ] {
        ensure!(
            driver.matches(old).count() == 1,
            "Unexpected shader selection call site"
        );
        *driver = driver.replacen(old, new, 1);
    }
    Ok(())
}
