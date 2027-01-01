//! Applied after driver_split, driver_mods and driver_ue. Only upgrade-image
//! staging still uses the CLI worker. Keep the profile, process, metadata and
//! publication hooks live so a failed run remains recoverable.
use anyhow::{Context, Result, ensure};

const ROWS: &str = r#"def _shader_rows_request(args, data):
    lib = _driver_library()
    raw = lib.feo_driver_shader_rows(json.dumps(args, default=os.fspath).encode(), data, len(data))
    return tuple(_driver_reply(lib, raw))


"#;

const SCAN_HOST: &str = r#"    host, env = use_host() if need_host and use_host else ((), env)
    host = list(host)
    key = measure(host)
    result = _driver_plan('mods', op='lookup', stamp=stamp, key=key)
    if result is None:
        if use_host and not host:
            files, env = use_host()
            host = list(files)
"#;

const SPLIT: &str = r#"    """Reuse or replace a shader package. Hash each installed candidate once."""
    def plan(op, **facts): return _driver_plan('splitops', op=op, **facts)
    PROG.stage('shader split', step='checking the inputs')
    start = plan('begin', pkg=pkg, logs=logs, provisional=bool(provisional),
                 write_tables=None if write_tables is None else bool(write_tables), damaged=bool(ALLOW_DAMAGED),
                 decoder=bool(oodle), dlc=bool(derive_dlc), compute=bool(derive_compute))
    write_tables = start['base']['write_tables']
    kf, outputkf, metaf = Path(start['key']), Path(start['output']), tool_inputs.split_meta_path(pkg)
    try:
        inputs, siblings, play = tool_inputs.split_base_inputs(repo, roms, mains, g, env=env,
            provisional=provisional, dlc_roms=dlc_roms, glslc_play=glslc_play,
            modules=modules, package_key_fn=package_key, **start['base'])
    except FileNotFoundError as e:
        raise BuildError(str(e)) from None

    host = []
    def use_host():
        nonlocal env
        if oodle and not host:
            PROG.set(step=start['host'])
            env = dict(env, **oodle())
            host.append(('files', [Path(env['DM_OODLE_HOST'])]))
        return host, env
    digest = scan_mod_shaders(py, repo, roms, mains, dlc_roms, mods, pkg, env, logs, inputs, g, use_host=use_host) if mods else None
    extra, need_host = _driver_plan('mods', op='split', stamp=kf, digest=digest)
    if extra: inputs.append(tuple(extra))
    active = mods if extra else ()
    last_host = use_host()[0] if need_host else []
    def measure(files):
        return tool_inputs.split_input_key(inputs, g, write_tables=write_tables, extra=files, fingerprint_fn=fingerprint)
    def promote(kind):
        nonlocal g, provisional, write_tables, env
        g = (derive_dlc if kind == 'dlc' else derive_compute)()
        provisional = write_tables = inputs[1] = inputs[2] = True
        env = dict(env, DM_GAMES_DIR=gamemod.join_games_dir([g.dir.parent, *gamemod.extra_dirs(env)]), DM_GAMES_FIRST='1')

    key = measure(last_host)
    registered = '' if write_tables else str(g.table('shader_map.tsv'))
    proof = fingerprint(key, ('files', [Path(__file__)])) if key and start['proof'] else None
    promoted, stamps = plan('proofs', pkg=pkg, key=proof, **start['capabilities'])
    if promoted:
        promote(promoted)
        key = measure(last_host)
    note, pkg_key = split_cache_valid(pkg, g, key, write_tables=write_tables, key_file=kf, output_key_file=outputkf)
    if note is not None:
        PROG.end(f'{note}, reused (inputs unchanged)')
        return pkg_key

    use_host()
    PROG.set(step='splitting')
    tmp, tables, log = (Path(start[k]) for k in ('tmp', 'tables', 'log'))
    rmtree(tmp)
    tables.mkdir(parents=True)
    job = plan('command', repo=repo, tmp=tmp, roms=roms, mains=mains, siblings=siblings, dlc=dlc_roms,
               play=play, mods=active, provisional=bool(provisional), decoder=bool(oodle),
               nro=bool(env.get('DM_NRO_DIR')), capture=bool(env.get('DM_GLSLC_CAPTURE') or env.get('DM_UE_SHADERS')),
               experimental=os.environ.get('DM_EXPERIMENTAL_BUILDER') == '1')
    if job['message']: nxb_note(job['message'])
    text = nxb_split(roms, mains, tmp, tool_inputs.SPLIT_CORE_TABLES, logs, g) if job['plain'] else None
    if text is None:
        def counted(line):
            if m := re.fullmatch(r'progress: (\d+)/(\d+)', line): PROG.set(done=int(m[1]), total=int(m[2]), unit='files')
        if manifest := job['manifest']: Path(manifest[0]).write_text(manifest[1])
        run([py, Path(job['script']), *job['args'], *map(Path, job['targets']), *job['extra']],
            log, env=dict(env, DM_SPLIT_REGISTERED_MAP=registered), on_line=counted)
    report = plan('report', pkg=pkg, keyed=bool(key), promoted=promoted, stamps=stamps, log=log, text=text,
                  tables=tables, id=g.id, profile=None if write_tables else [g.table(n) for n in tool_inputs.SPLIT_GENERATED_TABLES],
                  provisional=bool(provisional), damaged=bool(ALLOW_DAMAGED), decoder=bool(oodle),
                  mods=bool(active), play=bool(play), **start['capabilities'])
    if report['warning']: say(report['warning'])
    if report.get('empty'):
        media = [(magic, name) for magic, name in pg.MAGICS if name in NON_SHADER_MAGICS]
        unknown = unknown_headers((f for r in (*roms, *siblings, *dlc_roms) for f in pg.romfs_files(r)), 5, media)
        raise BuildError(plan('empty', message=report['empty'], unknown=unknown))
    if report['kind']: promote(report['kind'])
    for src, name, dst in report['copies']:
        shutil.copyfile(Path(src), Path(dst) if dst else g.table(name))
    if report['error']: raise BuildError(report['error'])
    for path in (kf, outputkf, metaf): rmtree(path)
    swap_in(Path(start['staged']), pkg)
    rmtree(tmp)
    if meta := report['metadata']:
        key = measure(host if meta['unreadable'] else ())
        pkg_key = package_key(pkg)
        outputkf.write_text(split_output_key(pkg, g, pkg_key, write_tables=write_tables) + '\n')
        tool_inputs.write_split_meta(pkg, repo=repo, roms=roms, mains=mains, env=env, **meta)
        kf.write_text(f'{key}\n{report["note"]}\n')
    for path, contents in report['stamps']:
        if contents: Path(path).write_text(contents)
        else: rmtree(Path(path))
    PROG.end(report['note'])
    return pkg_key


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    const HOOK: &str = "# feo shader split operations ";
    ensure!(!driver.contains(HOOK), "Duplicate shader split operations");
    for (start, end, source, body) in [
        (
            "def _shader_rows_request(",
            "def _feo_shader_rows(",
            "97de7b5663943ea019e48d0c061cbd0eaf330e7c95e93b6545f19185461287c1",
            ROWS,
        ),
        (
            "    def acquire():\n        nonlocal env\n        files, env = use_host()",
            "        step, log, script, args = _driver_plan('mods'",
            "bc9367526afed2fabae623e7760ff9015ef4094ef02f931aef3081c53b67d1a1",
            SCAN_HOST,
        ),
        (
            "    \"\"\"The shader split into pkg,",
            "def _shader_selection(",
            "582046ad2b9c7ec5b762b6a8b1d81bbc210f406b5a1de19a43f00c16f8b65d88",
            SPLIT,
        ),
    ] {
        let at = driver
            .find(start)
            .context("Missing shader split operations hook")?;
        let stop = at
            + driver[at..]
                .find(end)
                .context("Missing shader split operations boundary")?;
        ensure!(
            driver.matches(start).count() == 1
                && driver.matches(end).count() == 1
                && crate::hash(&driver.as_bytes()[at..stop]) == source,
            "Unexpected shader split operations at {start}"
        );
        driver.replace_range(at..stop, body);
    }
    let signature = "    lib.feo_driver_formats.restype = ctypes.c_void_p\n";
    ensure!(
        driver.matches(signature).count() == 1,
        "Unexpected driver library hook"
    );
    let at = driver.find(signature).unwrap() + signature.len();
    driver.insert_str(at, "    lib.feo_driver_shader_rows.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_size_t)\n    lib.feo_driver_shader_rows.restype = ctypes.c_void_p\n");
    let ops = crate::hash(include_bytes!("../../packer/src/driver_splitops.rs"));
    let shared = crate::hash(include_bytes!("../../packer/src/driver_split_shared.rs"));
    driver.push_str(&format!("\n{HOOK}{ops} {shared}\n"));
    Ok(())
}
