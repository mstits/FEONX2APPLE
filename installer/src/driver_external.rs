//! Preserve the driver's repr-based fingerprints, decoder callback and
//! interruptible publication helper. Only metadata crosses the JSON bridge.
use anyhow::{Context, Result, ensure};

const DECODER: &str = r#"def _feo_external(op, **facts):
    result = _driver_plan('external', op=op, **facts)
    if isinstance(result, dict) and 'errno' in result:
        raise OSError(result['errno'], os.strerror(result['errno']), result['path'])
    return result


def dlc_decoder_sources(repo, work, game, dlc_roms):
    main, images, empty = _feo_external('decode', game=game, roots=dlc_roms)
    if empty is not None: return {k: tuple(v) for k, v in empty.items()}
    main, key = Path(main), None
    if images is not None:
        imgs = [(path, size, int(ns)) for path, size, ns in images]
        key = fingerprint('dlc-sources 1', imgs, ('files', [main]) if main.is_file() else None,
                          ('files', python_tool_files(repo, 'dm/games/profile_guess.py', ('dm/games', 'dm/tools', 'dm/gfx/tools'))))
        text = _feo_external('recall', work=work, key=key)
        if text is not None:
            try: return {k: tuple(v) for k, v in json.loads(text).items()}
            except (ValueError, AttributeError, TypeError): pass
    src = pg.decoder_sources(dlc_roms, mains=[main] if main.is_file() else ())
    if key:
        try:
            text = json.dumps(src)
            if json.loads(text) != {k: list(v) for k, v in src.items()}: text = None
        except (TypeError, ValueError): text = None
        _feo_external('store', work=work, key=key, text=text)
    return src


"#;

const STAGE: &str = r#"def stage_external_dlc(work, source):
    dst = work / 'external-dlc'
    tmp, out = dst.with_suffix('.partial'), dst / 'aoc'
    if any(source.is_relative_to(p.resolve()) for p in (dst, tmp, dst.with_suffix('.old.partial'))):
        raise BuildError(f'--aoc-dir must be outside the DLC staging area: {source}')

    def snapshot(rows):
        return [(name, [ino, size, int(mt), int(ct)]) for name, (ino, size, mt, ct) in rows]

    PROG.stage('stage external DLC', step='checking inputs')
    try:
        inputs, old = _feo_external('inspect', source=source, out=out)
        def stamp(rows): return fingerprint(source, snapshot(inputs), snapshot(rows))
        kept = old is not None and reused(dst / 'inputs.key', stamp(old)) is not None
        if not kept:
            PROG.set(step='copying images')
            rmtree(tmp)
            try:
                written = _feo_external('copy', source=source, staged=tmp / 'aoc', inputs=inputs)
                (tmp / 'inputs.key').write_text(stamp(written) + '\n')
                swap_in(tmp, dst)
            finally: rmtree(tmp)
    except OSError as e:
        raise BuildError(f'cannot stage DLC from --aoc-dir {source}: {e}') from e
    PROG.end(f'{len(inputs)} DLC' + (', reused (inputs unchanged)' if kept else ''))
    return out if inputs else None


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    ensure!(
        !driver.contains("def _feo_external(")
            && driver.contains("def _driver_plan(stage, **facts):"),
        "Unexpected external DLC bridge"
    );
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_external.rs"));
    let image = crate::hash(include_bytes!("../../packer/src/image_index.rs"));
    for (first, after, body) in [
        (
            "def dlc_decoder_sources(repo, work, game, dlc_roms):",
            "def check_formats(dirs):",
            DECODER,
        ),
        (
            "def stage_external_dlc(work, source):",
            "def extract_aoc(",
            STAGE,
        ),
    ] {
        ensure!(
            driver.matches(first).count() == 1 && driver.matches(after).count() == 1,
            "Unexpected external DLC boundaries at {first}"
        );
        let start = driver.find(first).context("Missing external DLC entry")?;
        let end = start
            + driver[start..]
                .find(after)
                .context("Missing external DLC boundary")?;
        driver.replace_range(
            start..end,
            &format!("# feo external DLC {stamp} {image}\n{body}"),
        );
    }
    Ok(())
}
