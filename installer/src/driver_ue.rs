//! Keep the pinned archive reader, host callbacks and swap_in implementation.
//! Rust inventories loose files and plans cache reuse and publication.
use anyhow::{Context, Result, ensure};

const SCAN: &str = r#"def _ue_plan(op, **fields):
    return _driver_plan('ue', op=op, **fields)


def _ue_romfs_sig(src, uepak):
    root = Path(src)
    signature, tocs = _ue_plan('scan', root=root, image=bool(rfs.is_image(src)))
    if not tocs: return signature
    linked = [Path(path) for toc in tocs for path in uepak.toc_ucas_paths(Path(toc))]
    return _ue_plan('references', root=root, files=signature['files'], linked=linked)


"#;

const SCHEDULE: &str = r#"    stamps = {v: ue_stamp(d, repo) for v, d in dirs.items()}
    aoc_stamp = ue_aoc_stamp(dlc_roms, main_path, repo) if dlc_roms else None
    plan = _ue_plan('schedule', versions=[(v,d,stamps[v]) for v,d in dirs.items()],
                    work=work, logs=logs, dlc=aoc_stamp, tags=[_dlc_ue_tag(r) for r in dlc_roms])
    if plan['remove']: rmtree(Path(plan['remove']))
    PROG.stage('UE shader decode')
    if plan['reuse'] is not None:
        say(plan['reuse'])
        PROG.end('reused')
        return
    t0, host = time.time(), None
"#;

const JOBS: &str = r#"    def execute(task, src, main, addon):
        label = task['label']
        jd, rd, log, out = (Path(task[k]) for k in ('job', 'run', 'log', 'partial'))
        listing, n = decode_root(src, main, jd, rd, log, label)
        message, counts = _ue_plan('listing', label=label, source=str(src), dlc=addon, pending=n or 0,
                                   entries=[(str(x.get('name', '')), x['shaders'], str(x.get('compression') or '')) for x in (listing or ())])
        if message: say(message)
        if listing:
            if n: run_oodle(jd, rd, log, label, n)
            if not addon: rmtree(out)
            uepak.finish(str(jd), str(out))
        return jd, rd, out, counts

    def publish(out, dest, label, before, snapshot, cleanup=()):
        (out / 'stamp').write_text(before)
        error = _ue_plan('validate', label=label, before=before, after=snapshot())
        if error:
            for path in (out, *cleanup): rmtree(path)
            PROG.end(ok=False)
            raise BuildError(error)
        swap_in(out, dest)

    base, addons = [], []
    for task in plan['jobs']:
        v = task['label']
        d = dirs[v]
        jd, rd, out, counts = execute(task, rfs.source(d), d / 'ExeFS/main', False)
        publish(out, d / 'ue_shaders', v, stamps[v], lambda: ue_stamp(d, repo), (jd, rd))
        rmtree(jd); rmtree(rd)
        base.append(counts[1])
    pending = plan['addons']
    if pending is not None:
        partial = Path(pending['partial'])
        rmtree(partial); partial.mkdir(parents=True)
        for r, task in zip(dlc_roms, pending['jobs'], strict=True):
"#;

const FINISH: &str = r#"            jd, rd, _, counts = execute(task, r, main_path, True)
            if counts[0]: addons.append(counts)
            rmtree(jd); rmtree(rd)
    summary, total = _ue_plan('summary', base=base, addons=addons)
    if pending is not None:
        if summary: say(summary)
        publish(partial, Path(pending['dest']), 'DLC', aoc_stamp, lambda: ue_aoc_stamp(dlc_roms, main_path, repo))
    PROG.end(f'{total} shaders in {hms(time.time() - t0)}')
"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_ue.rs"));
    let scan = format!("# feo Unreal shader cache {stamp}\n{SCAN}");
    ensure!(
        !driver.contains("# feo Unreal shader cache "),
        "Duplicate UE cache adapter"
    );
    const LAST_LINE: &str = "    PROG.end(f'{total:,} shaders in {hms(time.time() - t0)}')\n";
    for (start, end, body) in [
        (
            "def _ue_romfs_sig(src, uepak):",
            "def _dlc_ue_tag(root):",
            scan.as_str(),
        ),
        (
            "    return 'ue-archives-v3\\n' + json.dumps(payload,",
            "\n",
            "    return _ue_plan('stamp', payload=payload)",
        ),
        (
            "    return 'ue-aoc-archives-v1\\n' + json.dumps(payload,",
            "\n",
            "    return _ue_plan('stamp', payload=payload)",
        ),
        (
            "    stamps = {v: ue_stamp(d, repo)",
            "    def decode_root(src_romfs,",
            SCHEDULE,
        ),
        (
            "    for v, d in todo.items():",
            "            s = str(r)\n            if not any(f.endswith(('.pak', '.utoc'))",
            JOBS,
        ),
        ("            dlc_id = _dlc_ue_tag(r)", LAST_LINE, FINISH),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected UE cache hook {start}"
        );
        let at = driver.find(start).context("Missing UE cache hook")?;
        let mut stop = at
            + driver[at..]
                .find(end)
                .with_context(|| format!("Missing UE cache boundary {end}"))?;
        if end == LAST_LINE {
            stop += end.len();
        }
        driver.replace_range(at..stop, body);
    }
    Ok(())
}
