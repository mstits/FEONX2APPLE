//! Keep live Game and profile_guess callbacks, process management and
//! atomic publication in the driver. Rust owns decisions between callbacks.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"def _regions(op, **facts):
    return _driver_plan('regions', op=op, **facts)


def _region_cache(g, rid=None, mac_only=False):
    return _regions('cache', lines=(g.dir / 'game.tsv').read_text(encoding='utf-8').splitlines(),
                    rid=rid, mac_only=bool(mac_only))


def heap_checked(g): return _region_cache(g)['heap']
def rewrite_id(patched): return _regions('rewrite', patched=patched)
def region_checked(g, patched, mac_only=False): return _region_cache(g, rewrite_id(patched), mac_only)['regions']
def checked_cap(g): return _region_cache(g)['cap']


def _check_run(repo, d, patched, work, env, logs, g, *, heap, aoc=None):
    window = HEAP_CHECK_NNMAIN_SECS if heap else REGION_CHECK_NNMAIN_SECS
    cfg = _regions('setup', heap=heap, work=work, logs=logs, limit=HEAP_CHECK_SECS, window=window,
                   romfs=str(rfs.source(d)), map=str(g.table('shader_map.tsv')),
                   alias=g.get('mem_alias') if heap else None, aoc=str(aoc) if aoc else None)
    host, rd, log = (Path(cfg[k]) for k in ('host', 'run', 'log'))
    table = Path(cfg['table']) if cfg['table'] else None
    PROG.set(step='building the Mac host')
    build_mac_host(repo, host, env, logs, g)
    rmtree(rd)
    henv = dict(env, **cfg['env'])
    if table:
        table.unlink(missing_ok=True)
        henv.pop('DM_ALIAS_SIZE', None)
    for key in ('DM_SAVE', 'DM_TEMP', 'DM_MSL_DIR'): Path(henv[key]).mkdir(parents=True)
    PROG.set(step='booting the game')
    start, seen = time.time(), None
    def done():
        nonlocal seen
        stop, seen = _regions('poll', heap=heap, log=log, started=seen, now=time.time(), window=window)
        return stop
    rc = boot_mac(host, patched, henv, rd, log, cfg['seconds'], done)
    if heap: text = log.read_text(errors='replace')
    rmtree(rd)
    if not heap:
        try: text = log.read_text(errors='replace')
        except OSError: text = ''
    return start, rc, text, log, table


def heap_check(repo, d, patched, work, env, logs, g):
    PROG.stage('heap check')
    start, history = time.time(), {}
    while True:
        _, rc, text, log, _ = _check_run(repo, d, patched, work, env, logs, g, heap=True)
        signals = [(k, v, g.get(k, '')) for k, v in pg.heap_signals(text, g).items()]
        result = _regions('heap', text=text, rc=rc, history=history, rounds=HEAP_CHECK_ROUNDS,
                          signals=signals, depth=list(pg.depth_signal(text, g).items()))
        history = result['history']
        for line in result['messages']: say(line)
        if result['changes']:
            g = set_keys(g, dict(result['changes']), 'Heap check on the Mac',
                         edit=lambda lines: _regions('invalidate', lines=lines))
        if not result['again']: break
    p = g.dir / 'game.tsv'
    stamp = _regions('heap_stamp', profile=p.read_text(encoding='utf-8'), day=time.strftime('%Y-%m-%d'),
                     history=history, log=log, tail=result['tail'])
    atomic_text(p, stamp['profile'])
    if stamp['warning']: PROG.say(stamp['warning'])
    PROG.end(f'{stamp["how"]} in {hms(time.time() - start)}{stamp["suffix"]}', warn=stamp['unseen'])
    return type(g)(g.dir)


def region_check(repo, d, patched, work, env, logs, g, mac_only=False, *, aoc=None):
    PROG.stage('address regions')
    start, rc, ran, _, table = _check_run(repo, d, patched, work, env, logs, g, heap=False, aoc=aoc)
    depth = pg.depth_signal(ran, g)
    if depth:
        g = set_keys(g, depth, 'Address region check')
        for k, (v, why) in depth.items(): say(f'address regions: {k} {v}: {why}')
    try: rows = table.read_text(errors='replace')
    except OSError: rows = ''
    import nso_syms
    alias = int(g.get('mem_alias'), 0)
    sdk = d / 'ExeFS/sdk'
    syms = nso_syms.defined(nso_syms.load(sdk)) if sdk.exists() else {}
    current = int(g.get('stdalloc_cap', '0'), 0)
    plan = _regions('region', ran=ran, rc=rc, rows=bool(rows), checked=checked_cap(g), current=current)
    have = plan['have']
    if plan['calculate']:
        need = pg.stdalloc_cap_needed(pg.region_rows(rows, syms), alias)
        have, change, line = _regions('cap', current=current, need=need, path=g.dir / 'game.tsv')
        if change:
            g = set_keys(g, change, 'Address region check')
            say(line)
    try: unreal = pg.unreal_region_sites((patched / 'main.fixups.tsv').read_text(errors='replace'))
    except OSError: unreal = set()
    found, mac_stamp = pg.region_verdict(rows, alias, syms, REGION_CHECK_NNMAIN_SECS, have,
                                        mac_only=mac_only, stopped=plan['stopped'], host_sized=unreal)
    p = g.dir / 'game.tsv'
    stamp = _regions('region_stamp', profile=p.read_text(encoding='utf-8'), day=time.strftime('%Y-%m-%d'),
                     rid=rewrite_id(patched), mac_stamp=mac_stamp, empty=plan['empty'], found=found)
    for line in stamp['messages']: say(line)
    atomic_text(p, stamp['profile'])
    PROG.end(f'{stamp["how"]} in {hms(time.time() - start)}', ok=stamp['ok'])
    return type(g)(g.dir)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let mut start = driver.match_indices("\nHEAP_UNSEEN = ");
    let (i, _) = start.next().context("Missing heap check section")?;
    ensure!(start.next().is_none(), "Ambiguous heap check section");
    let j = i + driver[i..]
        .find("\nGLSLC_PLAY_SOURCE = ")
        .context("Missing address region boundary")?;
    for hook in [
        "heap_checked",
        "heap_check",
        "rewrite_id",
        "region_checked",
        "checked_cap",
        "region_check",
    ] {
        ensure!(
            driver[i..j].matches(&format!("\ndef {hook}(")).count() == 1,
            "Unexpected {hook} hook"
        );
    }
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_regions.rs"));
    driver.replace_range(
        i + 1..j + 1,
        &format!("# feo address checks {stamp}\n{BRIDGE}"),
    );
    Ok(())
}
