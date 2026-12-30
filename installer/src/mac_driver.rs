//! Specialize the temporary build driver for Apple silicon. The primary script
//! has already been checked by host::prepare and patched by the Rust adapters.
//! Its filename and the seed protocol's out_ipa key are part of the old API.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

// Match whole blocks between unambiguous anchors. Disable the install on pin
// drift instead of shipping a partial specialization of a shared build step.
fn edit(source: &mut String, changes: &[(&str, &str, &str)]) -> Result<()> {
    for &(first, next, replacement) in changes {
        let mut matches = source.match_indices(first);
        let (start, _) = matches
            .next()
            .with_context(|| format!("Missing build marker {first:?}"))?;
        ensure!(matches.next().is_none(), "Ambiguous build marker {first:?}");
        let after = start + first.len();
        let end = if next.is_empty() {
            after
        } else {
            after
                + source[after..]
                    .find(next)
                    .with_context(|| format!("Missing build boundary {next:?}"))?
        };
        source.replace_range(start..end, replacement);
    }
    Ok(())
}

fn settings(driver: &mut String) -> Result<()> {
    edit(
        driver,
        &[
            (
                "# Unsigned IPA",
                "import ast,",
                "# Local Mac game preparation for FEONX2APPLE.\n",
            ),
            (
                "OUT_IPA = ''",
                "ICON = ''",
                "OUT_IPA = ''\nAPP_NAME = ''\nBUNDLE_ID = ''\n",
            ),
            ("ROMFS = 'bundle'", "MAC_SIGN = ", "PLATFORM = 'mac-app'\n"),
            ("TEAM_ID = ''", "LANGUAGE = ", ""),
            (
                "PSO_GPUS = ''",
                "PROFILE_OUT = ",
                "PSO_GPUS = ''\nMOTION = True\nSURVEY_ONLY = False\n",
            ),
            (
                "    ap = argparse.ArgumentParser(prog='build_ipa_from_nsp.py',",
                "    ap.add_argument('nsp_dir'",
                r#"    ap = argparse.ArgumentParser(prog='build_ipa_from_nsp.py', allow_abbrev=False,
        description='Prepare a local game for Apple silicon macOS.')
"#,
            ),
            (
                "    ap.add_argument('-p', '--package'",
                "    ap.add_argument('--romfs-overlay'",
                r#"    ap.add_argument('-p', '--package', help='version to prepare, e.g. v0 (default is the newest)')
    ap.add_argument('-o', '--out', help='output .app path or directory (default is <game name>.app)')
    ap.add_argument('--app-name', help='Mac app display name')
    ap.add_argument('--bundle-id', help='Mac bundle ID (default is DM_BUNDLE_ID or org.nxnative.<title ID>)')
"#,
            ),
            ("the iPhone or Mac app", "", "the Mac app"),
            (
                "    ap.add_argument('--platform'",
                "    ap.add_argument('--icon'",
                r#"    ap.add_argument('--platform', choices=('mac-app', 'mac'), default=PLATFORM,
                    help='mac-app builds a standalone app (default). mac prints the host run command.')
"#,
            ),
            (
                "    ap.add_argument('--team-id'",
                "    ap.add_argument('-l', '--language'",
                "",
            ),
            (
                "    ap.add_argument('--cheat-file'",
                "    ap.add_argument('--prefill-msl'",
                r#"    ap.add_argument('--cheat-dir', metavar='DIR', help='destination for downloaded cheats')
    ap.add_argument('--fetch-cheats', action=argparse.BooleanOptionalAction, default=False,
                    help='fetch available cheats for this build ID (default is off)')
"#,
            ),
            (
                "    ap.add_argument('--keep-extracted'",
                "    ap.add_argument('--env-file'",
                r#"    ap.add_argument('--keep-extracted', action=argparse.BooleanOptionalAction, help='Mac builds always retain extracted files')
    ap.add_argument('--work-dir', help='build folder for this game, including shader cache and temporary files')
    ap.add_argument('--build-root', metavar='DIR', help='parent of per-game build folders. --work-dir takes precedence')
"#,
            ),
            (
                "    ap.add_argument('--gpu'",
                "    ap.add_argument('--prebake'",
                r#"    ap.add_argument('--gpu', help='pipeline archive targets, comma-separated (default is this Mac). Use none to skip')
"#,
            ),
            (
                "    ap.add_argument('--nvn-runtime-python'",
                "    ap.add_argument('--program'",
                r#"    ap.add_argument('--motion', action=argparse.BooleanOptionalAction, help='use controller motion (default is on)')
    ap.add_argument('--survey-only', action='store_true', help='only survey an unregistered title')
"#,
            ),
            ("def real_team_id(", "def icon_file(", ""),
            ("def say_push_romfs(", "def report_fix_coverage(", ""),
            ("artifact='IPA'", "", "artifact='Mac app'"),
            (
                "and embedded in the iOS app (gen_embed.py)",
                "",
                "and packaged in the Mac app",
            ),
            (
                "it is extracted into the IPA",
                "",
                "it is extracted into the Mac app",
            ),
            (
                "its shaders are incomplete and the IPA",
                "",
                "its shaders are incomplete and the app",
            ),
            ("the IPA goes without them", "", "the app goes without them"),
        ],
    )
}

fn pipeline(driver: &mut String) -> Result<()> {
    edit(
        driver,
        &[
            (
                "    prepare_xcode = args.prepare_xcode",
                "    romfs_overlay = getattr(args,",
                r#"    platform = args.platform or PLATFORM
    if platform not in ('mac', 'mac-app'): raise BuildError(f'Unsupported Mac build target {platform}')
    mac = True
    mac_pack = platform == 'mac-app'
"#,
            ),
            (
                "    if seen_shaders and not mac:",
                "    if args.mac_sign",
                "",
            ),
            (
                "    if mac and prepare_xcode:",
                "    if mac and not apple_silicon()",
                "",
            ),
            (
                "    if prepare_xcode and not keep:",
                "    gpu_opt =",
                "    romfs_mode = 'bundle'\n",
            ),
            (
                "_seed_hooks.validate_seed_args(args, prepare_xcode)",
                "",
                "_seed_hooks.validate_seed_args(args, False)",
            ),
            (
                "    if speedfix is not None:",
                "    if seen_shaders and not g.table",
                "",
            ),
            (
                "    out_ipa = out_file or out_home / g.get('ipa')",
                "    xlate = repo / 'dm/gfx/tools/dmsh_xlate_bin/",
                r#"    out_ipa = out_file
    if mac_pack and out_file and out_file.suffix != '.app': raise BuildError(f'Expected an .app path, got {out_file}')
    say(f'Mac build folder (extracted files are kept): {work}')
"#,
            ),
            (
                " + 4 - (prepare_xcode or (mac and not mac_pack)))",
                "\n",
                " + 3 + mac_pack)",
            ),
            (
                "    args, repo, prepare_xcode, platform, mac, mac_pack, seen_shaders, shell_fw, keep, romfs_mode, shader_files,",
                "",
                "    args, repo, platform, mac, mac_pack, seen_shaders, keep, romfs_mode,",
            ),
            (
                "work, out_ipa, project, workspace, saved_signing, xlate",
                "",
                "work, out_ipa, xlate",
            ),
            (
                "base, app_name, xcode_projects=None, out_file",
                "",
                "base, app_name, out_file",
            ),
            (
                "edition=None, speedfix=None, nsz=None",
                "",
                "edition=None, nsz=None",
            ),
            // The Rust app packer rejects embedded Python installations.
            (
                "    runtime_python = getattr(args,",
                "    glslc = gfx ==",
                "",
            ),
            (
                "use_nvn_runtime, runtime_python, glslc",
                "",
                "use_nvn_runtime, glslc",
            ),
            (
                "runtime_python=runtime_python, romfs=romfs,",
                "",
                "romfs=romfs,",
            ),
            (
                "prebake=False, runtime_python=None, romfs=None,",
                "",
                "prebake=False, romfs=None,",
            ),
            (" ('--runtime-python', runtime_python),", "", ""),
            (
                "    team_id = resolve_team_id(",
                "    # the app version is the packed version",
                r#"    bundle_id = (args.bundle_id or BUNDLE_ID or env.get('DM_BUNDLE_ID') or '').strip() or f'org.nxnative.{app:016x}'
"#,
            ),
            (
                "existing=existing, prepare_xcode=prepare_xcode,",
                "",
                "existing=existing,",
            ),
            (
                "out_ipa=None if prepare_xcode else out_ipa",
                "",
                "out_ipa=out_ipa",
            ),
            (
                "bundle_id, None if prepare_xcode else out_ipa,",
                "",
                "bundle_id, out_ipa,",
            ),
            (
                "    ios_variant = prepare_acnh_ios_variant(",
                "    if nd := captured_nros",
                "",
            ),
            (
                "seen_shaders, prepare_xcode, nvn_gl, aoc)",
                "",
                "seen_shaders, False, nvn_gl, aoc)",
            ),
            (
                "None if mac else ios_wants_pulling(g, ios_gpus(gpu_opt), prepare_xcode, env)",
                "",
                "None",
            ),
            (
                "    if jit and not mac and not mac_pack:",
                "    env_file = build_env_file(",
                "",
            ),
            (
                "    if not motion: say('motion (gyro)",
                "    discovered = {}",
                "    if not motion: say('Controller motion disabled')\n",
            ),
            // Stop exactly after both Mac returns. Keep the SIGTERM and cleanup paths.
            (
                "\n    if getattr(args, 'in_programs', None) is not None:   # a program of the game: the app its first",
                "NSP_FOLDER = None",
                "",
            ),
            ("class IpaWatch:", "def env_file_pairs(", ""),
            ("def prepare_acnh_ios_variant(", "def mac_host(", ""),
            // Mac runs still use prepare_jit_capture, only the mobile boot recording goes.
            ("JIT_ROUTE_SECS =", "def uses_jit(", ""),
            ("def jit_boot_done(", "def capture_shaders(", ""),
        ],
    )
}

fn shaders(driver: &mut String) -> Result<()> {
    edit(
        driver,
        &[
            // A Mac build must not accept a stale mobile stamp, or remove an
            // old phone build's files when it prunes its own Metal caches.
            (
                "return _seed_hooks.restore_chain_tables_from_ios(g, sh, chain, seed_dir)",
                "",
                "return False",
            ),
            (
                "    old = [p for d in (sh / 'cache', sh / 'ios')",
                "    gone, size = [], 0",
                r#"    old = [p for p in listing(sh / 'cache', r'b-[0-9a-f]{12}') if p.is_dir()]
    old += [p for p in listing(sh, r'mac-b-[0-9a-f]{12}\.key') if p.is_file()]
    old += [p for p in listing(sh / 'cache', r'b-[0-9a-f]{12}\.img(\.part)?') if p.is_file()]
"#,
            ),
            (
                "pkg_key=None, mac=False, seen=None, pull=None,",
                "",
                "pkg_key=None, mac=True, seen=None, pull=None,",
            ),
            (
                "reuse=True, mac=False, provisional=False, dlc_roms=",
                "",
                "reuse=True, mac=True, provisional=False, dlc_roms=",
            ),
            (
                "reuse=True, mac=False, provisional=False, fixed=False,",
                "",
                "reuse=True, mac=True, provisional=False, fixed=False,",
            ),
            (
                "def check_prereqs(env, xlate, mac=False):",
                "\n",
                "def check_prereqs(env, xlate, mac=True):",
            ),
            ("'xcodegen': 'brew install xcodegen', ", "", ""),
            ("    if mac: del tools['xcodegen']\n", "", ""),
            (
                "    sdk_out = None if mac else check_ios_sdk(",
                "    mtl = subprocess.run(",
                "    mtl_sdk = 'macosx'\n    check_sdk_version(env, mtl_sdk)\n",
            ),
            ("def check_ios_sdk(", "def check_sdk_version(", ""),
            (
                "for sdk in ('macosx', 'iphoneos')",
                "",
                "for sdk in ('macosx',)",
            ),
            (
                "def pack_libraries(sh, chain, pull=None):",
                "    def report(step):",
                "def pack_libraries(sh, chain):\n",
            ),
            (
                "    _mac_stamp = shader_lib.read_stamp(",
                "    shader_lib.pack(sh / 'cache'",
                "",
            ),
            (
                "    _seed_hooks.sync_ios_library_stamp(",
                "def build_shaders(",
                "\n\n",
            ),
            (
                "    \"\"\"The iOS shader libraries",
                "    chain = chain_of(repo)",
                r#"    if not mac: raise BuildError('Only Mac shader output is supported')
    log = logs / 'dmsh_build.log'
    PROG.stage('Mac shaders')
"#,
            ),
            (
                "    out = sh / 'partial' if seen else sh / 'cache' if mac else ios",
                "    pso_pairs, geo_pairs =",
                r#"    out = sh / 'partial' if seen else cache
    libs = out / f'b-{chain}'
    kmac = out / 'key' if seen else sh / f'mac-b-{chain}.key'
"#,
            ),
            (
                "        # Each target checks only its own key",
                "        if not seen and shader_lib.has_library(libs):",
                "        note = reused(kmac, key)\n",
            ),
            (
                "            if seed_note is not None and seed_note != note:",
                "and (seen or chain_tables(",
                "            note = seed_note\n        if shader_lib.has_library(libs) and note is not None ",
            ),
            (
                "            if key and not (kmac if mac else kf).is_file():",
                "                except OSError: pass",
                r#"            if key and not kmac.is_file():
                try: kmac.write_text(f'{key}\n{note}\n', encoding='utf-8')
"#,
            ),
            (
                "    if not seen and (not mac or key is None or reused(kf, key) is None):",
                "    if seen: rmtree(out)",
                "",
            ),
            (
                "    # The Metal work follows from what the build produces:",
                "    if seen: benv['DMSH_CAS']",
                r#"    benv = dict(env, XLATE=str(xlate), DMSH_TARGETS='mac')
    benv.pop('IOSOUT', None)
    if ALLOW_OTHER_METAL: benv['DM_ALLOW_OTHER_METAL'] = '1'
"#,
            ),
            (
                "[sh / 'cache'] if mac else [sh / 'cache', ios] if keep_mac else [ios]",
                "",
                "[cache]",
            ),
            (
                "prepare_shader_prefill(sh, ios, env, benv, g, chain, mac, keep_mac,",
                "",
                "prepare_shader_prefill(sh, None, env, benv, g, chain, mac, False,",
            ),
            (
                "            if not mac: shader_lib.remove_image(ios / f'b-{chain}')\n",
                "",
                "",
            ),
            ("    what = 'Mac' if mac else 'iOS'", "", "    what = 'Mac'"),
            ("    if keep_mac: say(", "\n", ""),
            (
                "        for k in (kmac,) if mac else (kf, kmac) if keep_mac else (kf,): k.write_text(",
                "",
                "        kmac.write_text(",
            ),
            (
                "    \"\"\"What build_vk_shaders and build_gl_shaders share:",
                "    def products(d):",
                r#"    if not mac: raise BuildError('Only Mac shader output is supported')
    out = mac_out = mac_out or sh
    kmac, log = out / f'{api}.key', logs / f'{api}_shaders.log'
"#,
            ),
            ("    stamp = kmac if mac else kf", "", "    stamp = kmac"),
            (
                "    if not mac: rmtree(kf); rmtree(ios / api)",
                "    log_text = log.read_text",
                r#"    run([py, repo / f'dm/gfx/tools/{api}_shaders.py', *roots, mac_out, *options], log, env=dict(env, TMPDIR=env['WORK']))
    require_complete(mac_out, 'Mac')
"#,
            ),
            (
                "    mac_note = summary_note('macosx'",
                "    PROG.end(note)",
                r#"    note = summary_note('macosx', 'the Mac')
    if key: kmac.write_text(f'{key}\n{note}\n')
"#,
            ),
        ],
    )?;
    let call = "pack_libraries(sh, chain, None if mac else pull)";
    ensure!(
        driver.matches(call).count() == 2,
        "Unexpected shader pack calls"
    );
    *driver = driver.replace(call, "pack_libraries(sh, chain)");
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let entry = tree.join("scripts/build_ipa_from_nsp.py");
    let mut script = fs::read_to_string(&entry)?;
    let hooks = tree.join("dm/tools/build_seed_hooks.py");
    let mut seed = crate::pinned(
        &hooks,
        "09c492b541d2b37c5eacb7178583019bee2ff2751376109495222029c9a3f139",
    )?;
    settings(&mut script)?;
    pipeline(&mut script)?;
    shaders(&mut script)?;
    edit(
        &mut seed,
        &[
            (
                "    out_ipa = out_file or out_home / g.get('ipa')",
                "    _nsp.say(f'work folder (staged from build seed)",
                r#"    out_ipa = out_file
    if mac_pack and out_file and out_file.suffix != '.app':
        raise _nsp.BuildError(f'Expected an .app path, got {out_file}')
"#,
            ),
            (
                "'out_home': out_home, 'project': project, 'workspace': workspace,",
                "",
                "'out_home': out_home,",
            ),
            (
                "'saved_signing': saved_signing, 'xlate': xlate",
                "",
                "'xlate': xlate",
            ),
            (
                "'app_name': app_name, 'xcode_projects': None,",
                "",
                "'app_name': app_name,",
            ),
            (
                "    runtime_python = getattr(args,",
                "    if seen_shaders and gfx !=",
                "",
            ),
            (" 'runtime_python': runtime_python,", "", ""),
            (
                "for app_cand in [out_ipa] + list(prefill_msl):",
                "",
                "for app_cand in ([out_ipa] if out_ipa else []) + list(prefill_msl):",
            ),
            (
                "    pull = None if mac else _nsp.ios_wants_pulling(",
                "    ios = _nsp.build_shaders(",
                "    pull = None\n",
            ),
            (
                "def restore_chain_tables_from_ios(",
                "def seed_shader_reuse_note(",
                "",
            ),
            (
                "            ios_dirs=(work / 'shader/ios', seed_dir / 'shader/ios'),\n",
                "",
                "",
            ),
            (
                "target_plat='mac' if mac else 'ios'",
                "",
                "target_plat='mac'",
            ),
            (
                "            prefill_targets = {'mac'} if mac else",
                "            p_env, _ =",
                r#"            prefill_targets = {'mac'}
            overwrite_libs = (sh / 'cache' / f'b-{chain}',)
"#,
            ),
            ("def require_seed_jit(", "def say_no_icon(", ""),
        ],
    )?;
    // These two callers probe Metal independently of the driver. Neither is
    // part of the shader chain digest. Leave its lock and all inputs intact.
    for (file, digest) in [
        (
            "own_compilers.py",
            "672f88dbbf8066cfaa67c77fbd48e78d65e20f28caffac3d0415ae04eb0516d3",
        ),
        (
            "tool_lock.py",
            "c96934b0539523cc1fe404aee6bad0a5f0a982461fb5d1fbf2868c5ca1493546",
        ),
    ] {
        let path = tree.join("dm/gfx/tools").join(file);
        let mut source = crate::pinned(&path, digest)?;
        edit(
            &mut source,
            &[(
                "for sdk in ('macosx', 'iphoneos')",
                "",
                "for sdk in ('macosx',)",
            )],
        )?;
        fs::write(path, source)?;
    }
    fs::write(hooks, seed)?;
    fs::write(entry, script)?;
    Ok(())
}
