//! Apply after shader_rows, shader_keys and driver_lib. Keep the driver's
//! callable profile/host objects and progress hooks in the Python process.
use anyhow::{Context, Result, ensure};

const UPGRADE: &str = r#"    if not (app & 0xfff) or not dlc_roms: return None, False
    source = rfs.source(game)
    # The caller always unpacks the pair, even when no RomFS is available.
    if not Path(str(source)).exists(): return None, False
    if not rfs.is_image(source): return None, False
    result = _library_call('split', action=dict(stage='upgrade', game=game, app=app, dlc=dlc_roms))
    if result is None: return None, False
    stub, keep, message = result
    say(message)
    return rfs.Path(stub), keep
"#;

const SPLIT: &str = r#"    promoted = None
    def promote(kind):
        nonlocal g, provisional, write_tables, env, promoted
        g = (derive_dlc if kind == 'dlc' else derive_compute)()
        provisional = write_tables = inputs[1] = inputs[2] = True
        promoted = kind
        env = dict(env, DM_GAMES_DIR=gamemod.join_games_dir([g.dir.parent, *gamemod.extra_dirs(env)]), DM_GAMES_FIRST='1')

    with _library_stage() as send:
        def ask(stage, **fields): return send('split', action=dict(stage=stage, **fields))
        proof = fingerprint(key, ('files', [Path(__file__)])) if key and not write_tables and (derive_dlc or derive_compute) else None
        kind, stamps = ask('proofs', pkg=pkg, key=proof, dlc=bool(derive_dlc), compute=bool(derive_compute))
        if kind:
            promote(kind)
            key = tool_inputs.split_input_key(inputs, g, write_tables=write_tables, extra=last_host, fingerprint_fn=fingerprint)
        note, pkg_key = split_cache_valid(pkg, g, key, write_tables=write_tables, key_file=kf, output_key_file=outputkf)
        if note is not None:
            PROG.end(f'{note}, reused (inputs unchanged)')
            return pkg_key

        use_host()
        PROG.set(step='splitting')
        tmp = pkg.with_name(pkg.name + '.partial')
        rmtree(tmp)
        tables = tmp / 'tables'
        tables.mkdir(parents=True)
        def counted(line):
            if m := re.fullmatch(r'progress: (\d+)/(\d+)', line): PROG.set(done=int(m[1]), total=int(m[2]), unit='files')
        plain, message, args, outputs, extra, manifest = ask('prepare',
            tmp=tmp, roms=roms, mains=mains, siblings=sib_roms, dlc=dlc_roms, play=play_files,
            mods=mods if mod_digest else (), provisional=bool(provisional), decoder=bool(oodle),
            nro=bool(env.get('DM_NRO_DIR')), capture=bool(env.get('DM_GLSLC_CAPTURE') or env.get('DM_UE_SHADERS')),
            experimental=os.environ.get('DM_EXPERIMENTAL_BUILDER') == '1')
        if message: nxb_note(message)
        text = nxb_split(roms, mains, tmp, names, logs, g) if plain else None
        log = logs / 'shader_split.log'
        if text is None:
            if manifest: Path(manifest[0]).write_text(manifest[1])
            run([py, repo / 'dm/gfx/tools/shader_split.py', *args, tmp / 'pkg', *(tables / n for n in outputs), *extra],
                log, env=dict(env, DM_SPLIT_REGISTERED_MAP=registered_map), on_line=counted)
        report = ask('report', log=log, text=text, tables=tables, id=g.id,
                     profile=None if write_tables else [g.table(n) for n in tool_inputs.SPLIT_GENERATED_TABLES],
                     dlc=bool(derive_dlc), compute=bool(derive_compute), provisional=bool(provisional), damaged=bool(ALLOW_DAMAGED))
    if report['warning']: say(report['warning'])
    if report.get('empty'):
        media = [(magic, name) for magic, name in pg.MAGICS if name in NON_SHADER_MAGICS]
        unknown = unknown_headers((f for r in (*roms, *sib_roms, *dlc_roms) for f in pg.romfs_files(r)), 5, media)
        raise BuildError('\n'.join([report['empty']] + (['The largest files of no common media format, by first four bytes and extension:'] + unknown if unknown else [])))
    if report['kind']: promote(report['kind'])
    for name in report['copies']:
        shutil.copyfile(tables / name, g.table(name) if write_tables else pkg.with_name(name))
    if report['error']: raise BuildError(report['error'])
    rmtree(kf); rmtree(outputkf); rmtree(metaf)
    swap_in(tmp / 'pkg', pkg)
    rmtree(tmp)
    note, bad = report['note'], report['bad']
"#;

const STAMPS: &str = r#"    for kind, path, contents in stamps:
        if promoted == kind and contents: Path(path).write_text(contents)
        else: rmtree(Path(path))
"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (function, begin, end, body) in [
        (
            "stage_upgrade_split",
            "    if not (app & 0xfff) or not dlc_roms:",
            "    return rfs.Path(stub), keep_base_shaders\n",
            UPGRADE,
        ),
        (
            "split_shaders",
            "    dlckf, dlckey = ",
            "    note = (f'{int(m.group(1)):,} shaders' if m else '') + (f', {bad.group(1)} file(s) unreadable' if bad else '')\n",
            SPLIT,
        ),
        (
            "split_shaders",
            "    if promoted == 'dlc' and dlckey:",
            "    else: rmtree(cskf)\n",
            STAMPS,
        ),
    ] {
        let header = format!("\ndef {function}(");
        let mut hits = driver.match_indices(&header);
        let (start, _) = hits.next().with_context(|| format!("Missing {function}"))?;
        ensure!(hits.next().is_none(), "Ambiguous {function}");
        let block = driver[start + 1..].split("\ndef ").next().unwrap();
        ensure!(
            block.matches(begin).count() == 1 && block.matches(end).count() == 1,
            "Unexpected {function} boundaries"
        );
        let first = start + 1 + block.find(begin).unwrap();
        let last = start + 1 + block.find(end).unwrap() + end.len();
        ensure!(last > first, "Reordered {function} boundaries");
        driver.replace_range(first..last, body);
    }
    let revision = crate::hash(include_bytes!("../../packer/src/driver_split.rs"));
    driver.push_str(&format!("\n# Rust shader split {revision}\n"));
    Ok(())
}
