//! Adapt only the two Mac driver entry points after the pinned script's
//! metadata and input adapters. Package handles and callbacks stay live.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"from functools import cache as _driver_cache
_format_event = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_char_p)


@_driver_cache
def _driver_library():
    lib = ctypes.CDLL(str(_FEO_PACK.with_name('libfeo_module.dylib')))
    lib.feo_driver_build.argtypes, lib.feo_driver_build.restype = (ctypes.c_char_p,), ctypes.c_void_p
    lib.feo_driver_build_free.argtypes, lib.feo_driver_build_free.restype = (ctypes.c_void_p,), None
    lib.feo_driver_formats.argtypes = (ctypes.c_char_p, _format_event)
    lib.feo_driver_formats.restype = ctypes.c_void_p
    return lib


def _driver_plan(stage, **facts):
    lib = _driver_library()
    raw = lib.feo_driver_build(json.dumps(dict(stage=stage, **facts), default=os.fspath).encode())
    return _driver_reply(lib, raw)


def _driver_reply(lib, raw):
    if not raw: raise BuildError('Mac build planning failed')
    try: ok, result = json.loads(ctypes.string_at(raw))
    finally: lib.feo_driver_build_free(raw)
    if not ok: raise BuildError(result)
    return result


def _driver_sources(src):
    return [name for name, row in src.items() if name != 'graphics' and row and row[0]]


"#;

const SCAN: &str = r#"    if nup:
        app, fam = scan_nup(nup, wanted, explicit_program, packed_with)
    elif dump:
        app, fam = scan_dump(nsp_dir, wanted, requested, explicit_program, packed_with)
    else:
        app, fam = scan_existing_build(nsp_dir, wanted)
    try:
        _driver_plan('selected', app=app, expected=expect_tid, external=aoc_dir is not None,
                     dlc=len(fam['dlc']), package=str(fam['nup'].name) if nup and aoc_dir else None,
                     folder=str(nsp_dir) if aoc_dir else '')
    except BuildError:
        if nup: fam['nup'].close()
        raise
    if nup:
"#;

const GRAPHICS: &str = r#"    play = getattr(args, 'glslc_play', None) or ()
    use_nvn_runtime = getattr(args, 'nvn_runtime', False)
    render = _driver_plan('graphics', detected=src['graphics'][0], evidence=src['graphics'][1],
                          sources=_driver_sources(src), shaderless=g.get('shaderless', 'off') == 'on',
                          derived=bool(derived), play=bool(play), runtime=bool(use_nvn_runtime), pack=mac_pack,
                          gl=bool(gl_want), vk=bool(vk_want), seen=bool(seen_shaders))
    gfx = render['gfx']
    glslc, vkcap, glcap, nvn_gl, uedec = render['captures']
    if render['message']: say(render['message'])
    if render['error']: raise BuildError(render['error'])
    if render['metal']: check_metal(py, repo, env)
    for name in render['notes']: say(src[name][1])
    PROG.add(render['steps'])
"#;

const PIPELINE: &str = r#"    plan = _driver_plan('pipeline', app=app, pack=mac_pack, child=getattr(args, 'in_programs', None) is not None,
                        selected=bool(PROGRAM_INDEX), named=bool(app_name),
                        control=str(base / 'control.nacp') if mac_pack and not app_name else '',
                        bundle=args.bundle_id or BUNDLE_ID or env.get('DM_BUNDLE_ID') or '', existing=bool(existing),
                        version=pkg_ver, update=bool(mac_pack and app_name and picks[pkg_ver][1] is not None),
                        provisional=bool(provisional), derived=bool(derived), heap=bool(heapck),
                        regions=bool(HEAP_CHECK and not args.no_heap_check), seed=from_seed_arg is not None,
                        resplit=bool(resplit_unkeyed_seed_pkg), gfx=gfx, sources=_driver_sources(src),
                        damaged=bool(ALLOW_DAMAGED), glslc=bool(glslc), gl_want=bool(gl_want), hybrid=bool(nvn_gl),
                        output_file=bool(out_file), patches=bool(exefs_spec), raw_input=raw_input is not None,
                        glcap=bool(glcap), vkcap=bool(vkcap), dlc=bool(dlc_roms),
                        uedec=bool(uedec), runtime=bool(use_nvn_runtime), seen=bool(seen_shaders))
    bundle_id, update, output = plan['bundle'], plan['update'], plan['output']
"#;

fn edit(script: &mut String, changes: &[(&str, &str, &str)]) -> Result<()> {
    for &(start, stop, replacement) in changes {
        let mut positions = script.match_indices(start);
        let (at, _) = positions
            .next()
            .with_context(|| format!("Missing Mac build hook {start}"))?;
        ensure!(
            positions.next().is_none(),
            "Ambiguous Mac build hook {start}"
        );
        let after = at + start.len();
        let end = if stop.is_empty() {
            after
        } else {
            after
                + script[after..]
                    .find(stop)
                    .with_context(|| format!("Missing Mac build boundary {stop}"))?
        };
        script.replace_range(at..end, replacement);
    }
    Ok(())
}

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let (before, tail) = driver
        .split_once("def _main(args, cleanup):")
        .context("Missing Mac entry point")?;
    let (main, tail) = tail
        .split_once("def _run_build_pipeline(")
        .context("Missing Mac pipeline")?;
    let (pipeline, after) = tail
        .split_once("NSP_FOLDER = None")
        .context("Missing Mac pipeline end")?;
    let mut main = main.to_owned();
    let mut pipeline = pipeline.to_owned();
    edit(
        &mut main,
        &[
            (
                "    if platform not in ",
                "    romfs_overlay = ",
                r#"    mac = keep = True
    mac_pack, retention = _driver_plan('target', platform=platform, sign=bool(args.mac_sign), prebake=bool(args.prebake),
                                       keep=bool(KEEP_EXTRACTED if args.keep_extracted is None else args.keep_extracted))
"#,
            ),
            (
                "    if args.mac_sign and not mac_pack:",
                "    if mac and not apple_silicon()",
                "",
            ),
            (
                "    keep = KEEP_EXTRACTED if ",
                "    romfs_mode = ",
                "    if retention: say(retention)\n",
            ),
            (
                "    if want and not re.fullmatch(",
                "    if PROGRAM_INDEX and ",
                r#"    wanted, expect_tid = _driver_plan('titles', wanted=want, expected=(getattr(args, 'expect_title_id', None) or '').strip())
"#,
            ),
            (
                "    if nup:\n        app, fam = scan_nup(",
                "        say(f'{\"a NUP\"",
                SCAN,
            ),
            (
                "    elif dump:\n        app, fam = scan_dump(nsp_dir, int(",
                "        say(f'a dump folder:",
                "    elif dump:\n",
            ),
            (
                "    elif existing:\n        app, fam = scan_existing_build(",
                "        say(f'an existing build folder:",
                "    else:\n",
            ),
            (
                "    gb = sum(romfs_sizes.values())",
                "    dirs = {}",
                r#"    short, check_heap, steps = _driver_plan(
        'extraction', existing=bool(existing), versions=len(versions), sizes=list(romfs_sizes.values()),
        free=free_gb(work), dlc=bool(fam['dlc'] or aoc_dir), pack=mac_pack,
        provisional=bool(provisional), heap=bool(HEAP_CHECK and not args.no_heap_check))
    if short and not all((ex / v).exists() for v in versions): raise BuildError(f'less than {short} GB free on the volume of {work}')
    heapck = check_heap and not heap_checked(g)
    PROG.plan(steps)
"#,
            ),
            (
                "    if bad and provisional:",
                "    reg = g ",
                r#"    mismatch, sv, base_version = _driver_plan(
        'profile', id=g.id, provisional=bool(provisional), derived=bool(derived), mapped=has_committed_map,
        versions=[(v, picks[v][1] is None) for v in versions], package=pkg_ver, need=need, mismatches=bad)
    if mismatch:
        derived = mismatch
        say(f'{derived}: packing {pkg_ver} from a profile derived from it')
        versions, dirs = [pkg_ver], {pkg_ver: dirs[pkg_ver]}
"#,
            ),
            ("    sv = versions if ", "    game = dirs[pkg_ver]", ""),
            (
                "    gfx = 'none' if ",
                "    aoc = stage_external_dlc(",
                GRAPHICS,
            ),
            (
                "    base = next((dirs[v]",
                "\n",
                "    base = dirs[base_version]",
            ),
        ],
    )?;
    // Preserve the pinned return dictionaries and calls, sharing the
    // child cleanup and the parent host build between both Mac targets.
    let part = |start: &str, end: &str| -> Result<&str> {
        let (_, tail) = pipeline
            .split_once(start)
            .context("Missing Mac output stage")?;
        let (body, _) = tail
            .split_once(end)
            .context("Missing Mac output boundary")?;
        Ok(body)
    };
    let child = part(
        "# a program of the game: the app its first program's build packs takes these\n",
        "            return {'tid': app",
    )?;
    let app_result = part(
        "            return {'tid': app, 'profile': g.id, 'profile_dir': g.dir.parent, 'patched':",
        "\n",
    )?;
    let run_result = part(
        "            return {'tid': app, 'profile': g.id, 'profile_dir': g.dir.parent, 'work':",
        "\n        child_runs =",
    )?;
    let host = part(
        "        programs = ",
        "        if not icon: _seed_hooks.say_no_icon(",
    )?;
    let (siblings, host) = host.split_once('\n').context("Missing Mac host build")?;
    let dedent = |s: &str| {
        s.lines()
            .map(|line| line.strip_prefix("    ").unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let finish = format!(
        r#"    nvn_runtime = (py, repo / 'dm/gfx/tools/dmsh_live.py') if plan['runtime'] else None
    if output in ('app_child', 'run_child'):
{}
        if output == 'app_child':
            return {{'tid': app, 'profile': g.id, 'profile_dir': g.dir.parent, 'patched':{app_result}
        return {{'tid': app, 'profile': g.id, 'profile_dir': g.dir.parent, 'work':{}
    programs = {siblings} if plan['siblings'] else {{}}
{}
    if output == 'app':
"#,
        dedent(child),
        run_result.replace("seen_shaders and gfx == 'nvn'", "plan['partial']"),
        dedent(host)
    );
    edit(
        &mut pipeline,
        &[
            (
                "    if not app_name and ",
                "    app_version, stem,",
                PIPELINE,
            ),
            (
                "    if mac_pack and getattr(args, 'in_programs', None) is None and not icon",
                "",
                "    if output == 'app' and not icon",
            ),
            (
                "    if (not mac or mac_pack) and ",
                "\n",
                "    if output == 'app':",
            ),
            (
                "    if provisional or derived:   # (provisional)",
                "\n",
                "    if plan['own']:",
            ),
            (
                "_has_rom and provisional and heapck and",
                "",
                "_has_rom and plan['heap'] and",
            ),
            (
                "_has_rom and (provisional or derived) and HEAP_CHECK and not args.no_heap_check and",
                "",
                "_has_rom and plan['regions'] and",
            ),
            (
                "capture_gl=bool((provisional or derived) and not gl_want)",
                "",
                "capture_gl=plan['capture_gl']",
            ),
            (
                "    if glslc and not nvn_gl and (provisional or derived):",
                "",
                "    if plan['probe_gl']:",
            ),
            (
                "    dlc_uedec = not uedec and gfx == 'nvn' and",
                "",
                "    dlc_uedec = plan['probe_ue'] and",
            ),
            (
                "    if gfx == 'none':",
                "",
                "    if plan['shader'] == 'none':",
            ),
            (
                "    elif gfx == 'vulkan':",
                "\n",
                "    elif plan['shader'] == 'vk':",
            ),
            (
                "provisional=bool(provisional or derived or ALLOW_DAMAGED)",
                "",
                "provisional=plan['relaxed']",
            ),
            (
                "    elif gfx == 'gl':",
                "\n",
                "    elif plan['shader'] == 'gl':",
            ),
            (
                "    fixed, prov = ",
                "\n",
                "    fixed, prov = src.get('gl_fixed', (False,))[0], plan['relaxed']",
            ),
            (
                "if cap or fixed or from_seed_arg is not None or not has_romfs",
                "",
                "if cap or not plan['retry_gl'] or not has_romfs",
            ),
            (
                "if not cap and not fixed and from_seed_arg is None and has_romfs",
                "",
                "if not cap and plan['retry_gl'] and has_romfs",
            ),
            (
                "    elif from_seed_arg is not None and not resplit_unkeyed_seed_pkg:",
                "",
                "    elif plan['shader'] == 'seed':",
            ),
            (
                "        needs_oodle = src[",
                "\n",
                "        needs_oodle = plan['decoder']",
            ),
            (
                "        own = bool(provisional or derived)",
                "\n",
                "        own = plan['own']",
            ),
            (
                "    if provisional and not PROGRAM_INDEX and ",
                "\n",
                "    if plan['discover'] and not g.get('programs', ''):",
            ),
            (
                "    if mac_pack:   # a Mac app:",
                "        if not icon: _seed_hooks.say_no_icon(",
                &finish,
            ),
            (
                "    if mac:   # a Mac-only build ends",
                "        parts = {'font': font}",
                "    if output == 'run':\n        child_runs = programs\n",
            ),
            (
                "partial=seen_shaders and gfx == 'nvn'",
                "",
                "partial=plan['partial']",
            ),
        ],
    )?;
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_build.rs"));
    let mut helpers = String::new();
    for source in [
        include_bytes!("../../packer/src/driver_local.rs").as_slice(),
        include_bytes!("../../packer/src/languages.rs"),
        include_bytes!("../../packer/src/mac_manifest.rs"),
    ] {
        helpers.push_str(&format!("\n# feo driver helpers {}\n", crate::hash(source)));
    }
    *driver = format!(
        "{before}# feo build plan {stamp}\n{BRIDGE}def _main(args, cleanup):{main}def _run_build_pipeline({pipeline}NSP_FOLDER = None{after}{helpers}"
    );
    Ok(())
}
