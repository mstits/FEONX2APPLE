//! Applied after driver_split and driver_fingerprint. The profile, decoder
//! callback and grouped process runner remain live in the Mac driver.
use anyhow::{Context, Result, ensure};

const SCAN: &str = r#"def _mod_scan_has_unread(note):
    return _driver_plan('mods', op='unread', note=note)


def scan_mod_shaders(py, repo, roms, mains, dlc_roms, mods, pkg, env, logs, inputs, g, use_host=None):
    stamp, items, need_host = _driver_plan('mods', op='inputs', pkg=pkg, mods=mods)
    stats = [(tag, Path(v) if tag == 'stat' else v) for tag, v in items]
    def measure(extra):
        return fingerprint(*inputs, *stats, *split_profile_settings(g), *extra)
    def acquire():
        nonlocal env
        files, env = use_host()
        return list(files)
    host = acquire() if need_host and use_host else []
    key = measure(host)
    result = _driver_plan('mods', op='lookup', stamp=stamp, key=key)
    if result is None:
        if use_host and not host: host = acquire()
        step, log, script, args = _driver_plan('mods', op='prepare', repo=repo, logs=logs,
                                            roms=roms, mains=mains, mods=mods, dlc=dlc_roms)
        rmtree(Path(stamp))
        PROG.set(step=step)
        pkg.parent.mkdir(parents=True, exist_ok=True)
        rc = run([py, Path(script), *args], Path(log), env=env, fatal=False)
        result = _driver_plan('mods', op='report', log=log, failed=bool(rc), keyed=bool(key))
        if result['save']:
            note, include_host = result['save']
            _driver_plan('mods', op='publish', pkg=pkg, note=note, key=str(measure(host if include_host else ())))
    say(result['message'])
    return result['digest']


"#;

const SPLIT: &str = r#"    digest = scan_mod_shaders(py, repo, roms, mains, dlc_roms, mods, pkg, env, logs, inputs, g, use_host=use_host) if mods else None
    extra, need_host = _driver_plan('mods', op='split', stamp=kf, digest=digest)
    if extra: inputs.append(tuple(extra))
    active_mods = mods if extra else ()
    last_host = use_host()[0] if need_host else []
"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (first, after, expected, replacement) in [
        (
            "def _mod_scan_has_unread(note):",
            "def split_shaders(",
            "1e8361e60c64a25e51133764e586968b963ae89db046fe6c4bf25a1f8416c8dd",
            SCAN,
        ),
        (
            "    mod_digest = scan_mod_shaders(",
            "    # A damaged copy (ALLOW_DAMAGED)",
            "e8351dc41e11dfcea595fe0afa9c99933d120d7c2d2112154c66f55d9eeab8fb",
            SPLIT,
        ),
    ] {
        let start = driver
            .find(first)
            .with_context(|| format!("Missing shader mod hook {first}"))?;
        let stop = start
            + driver[start..]
                .find(after)
                .context("Missing shader mod boundary")?;
        ensure!(
            driver.matches(first).count() == 1
                && crate::hash(&driver.as_bytes()[start..stop]) == expected,
            "Unexpected shader mod hook {first}"
        );
        driver.replace_range(start..stop, replacement);
    }
    for (before, after) in [
        ("mods=mods if mod_digest else ()", "mods=active_mods"),
        ("has_mods=bool(mod_digest)", "has_mods=bool(active_mods)"),
    ] {
        let mut matches = driver.match_indices(before);
        let (at, _) = matches.next().context("Missing split mod input")?;
        ensure!(
            matches.next().is_none(),
            "Ambiguous split mod input {before}"
        );
        driver.replace_range(at..at + before.len(), after);
    }
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_mods.rs"));
    driver.push_str(&format!("\n# Rust mod shader scan {stamp}\n"));
    Ok(())
}
