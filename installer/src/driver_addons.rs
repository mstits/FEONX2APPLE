//! Bind the native add-on plan to the live package objects, progress
//! callbacks and the driver's AppleDouble-aware removal helper.
use anyhow::{Context, Result, ensure};

const BODY: &str = r#"    def plan(op, **facts):
        result = _driver_plan('addons', op=op, work=work, **facts)
        if 'errno' in result:
            raise OSError(result['errno'], os.strerror(result['errno']), result['path'])
        return result

    out = work / 'aoc'
    existing = bool(fam.get('extracted'))
    selected = not existing and bool(fam['dlc'])
    job = plan('prepare', existing=existing, selected=selected, nup=selected and bool(fam.get('nup')),
               dump=not existing and bool(fam.get('dump')))
    if 'invalid' in job:
        img = Path(job['invalid'])
        try: rfs.Image(img)
        except (OSError, ValueError, struct.error) as e: raise BuildError(f'{img}: invalid DLC RomFS image ({e})') from e
        raise BuildError(f"{img}: invalid DLC RomFS image ({job['reason']})")
    if job.get('clear_dump'): pack_dump.pack_dlc(app, {}, out)
    for path in job.get('remove', ()): rmtree(Path(path))
    if 'stage' not in job: return out if job['ready'] else None

    label, step = job['stage']
    PROG.stage(label, step=step)
    nup, rows = job['nup'], fam['dlc']
    built = bool(nup and _nxb_nups and getattr(fam['nup'], 'path', None) in _nxb_nups)
    batch = plan('select', app=app, built=built, titles=[tid for tid, _, _ in rows])
    for path in batch.get('remove', ()): rmtree(Path(path))
    if 'rows' in batch:
        packages = {rows[i][0]: rows[i][2] for i in batch['rows']}
        writer = pack_nup if nup else pack_dump
        args = (fam['nup'], app) if nup else (app,)
        opts = {} if nup else dict(aoc_base=fam.get('aoc_base'))
        try: writer.pack_dlc(*args, packages, out, say=lambda s: None, **opts)
        except writer.Error as e: raise BuildError(str(e)) from e
    PROG.end(batch['message'])
    return out


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let mut hits = driver.match_indices("def extract_aoc(");
    let (entry, _) = hits.next().context("Missing add-on staging entry")?;
    ensure!(hits.next().is_none(), "Ambiguous add-on staging entry");
    let start = entry
        + driver[entry..]
            .find('\n')
            .context("Missing add-on staging body")?
        + 1;
    let end = start
        + driver[start..]
            .find("def _build_reuse(")
            .context("Missing add-on staging boundary")?;
    ensure!(
        driver.contains("def _driver_plan(stage, **facts):")
            && crate::hash(&driver.as_bytes()[start..end])
                == "ff209ed4e60a13ef678ac38809b72fead83c5d7934399d6cd24bf1da06f3652a",
        "Unexpected Mac add-on staging revision"
    );
    let stage = crate::hash(include_bytes!("../../packer/src/driver_addons.rs"));
    let index = crate::hash(include_bytes!("../../packer/src/image_index.rs"));
    let validator = crate::hash(include_bytes!("../../native/romfs.rs"));
    driver.replace_range(
        start..end,
        &format!("    # feo add-ons {stage} {index} {validator}\n{BODY}"),
    );
    Ok(())
}
