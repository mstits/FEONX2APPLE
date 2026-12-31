//! Preserve the pinned call sites and closures that own Python objects.
//! Rust schedules operations between observations, including nested builds.
use anyhow::{Context, Result, ensure};
use std::fmt::Write;

const LOOP: &str = r#"    inputs = dict(seed=from_seed_arg is not None, resplit=bool(resplit_unkeyed_seed_pkg),
                  output_file=bool(out_file), patches=bool(exefs_spec), glslc=bool(glslc),
                  glcap=bool(glcap), vkcap=bool(vkcap), uedec=bool(uedec), dlc=bool(dlc_roms),
                  seen=bool(seen_shaders), nvn=gfx == 'nvn', raw_input=raw_input is not None)
    facts = dict(hybrid=bool(nvn_gl), wanted=bool(gl_want), decoder=plan['decoder'])
    kept = False
    sh, api = work / 'shader', plan['shader']
    observed_glslc = cap = oodle = derive_dlc = derive_compute = seen = trinity_overlay = nvn_runtime = None
    own = write_tables = plan['own']
    discovered, programs = {}, {}
    phase = 'begin'
    while phase:
        phase, operations = _driver_plan('driver_step', phase=phase, plan=plan, inputs=inputs, facts=facts)
        for op in operations:
            match op:
"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def _run_build_pipeline(")
        .context("Missing Mac pipeline entry")?;
    let start = start
        + driver[start..]
            .find("    app_version, stem, icon, stand_in = _feo_app_meta(")
            .context("Missing Mac metadata hook")?;
    let end = start
        + driver[start..]
            .find("NSP_FOLDER = None")
            .context("Missing Mac pipeline end")?;
    let body = &driver[start..end];
    ensure!(
        crate::hash(body.as_bytes())
            == "87020c68fcd3ae7ae02a2fa841433fccb53928ad153e3ade4843adeb35f5a647",
        "Unexpected Mac pipeline callback layout"
    );
    // Select complete call sites from the verified, Mac-specialized script.
    // Do not duplicate the seed, module, manifest or sibling callback ABIs.
    let block = |first: &str, next: &str| -> Result<&str> {
        let pos = body
            .find(first)
            .with_context(|| format!("Missing pipeline hook {first}"))?;
        let from = body[..pos].rfind('\n').map_or(0, |n| n + 1);
        let rest = &body[pos + first.len()..];
        let to = rest
            .find(next)
            .with_context(|| format!("Missing pipeline boundary {next}"))?;
        Ok(body[from..pos + first.len() + to].trim_end())
    };
    let line = |marker: &str| block(marker, "\n");
    let mut output = LOOP.to_owned();
    let mut hook = |name: &str, code: &str| -> Result<()> {
        writeln!(output, "                case '{name}':")?;
        let indent = code.len() - code.trim_start().len();
        for row in code.lines().filter(|row| !row.is_empty()) {
            writeln!(
                output,
                "                    {}",
                row.get(indent..)
                    .context("Unexpected indentation in Mac callback")?
            )?;
        }
        Ok(())
    };
    hook("metadata", block("app_version, stem", "    if mac_pack")?)?;
    hook(
        "default_output",
        line("if mac_pack and not out_file")?
            .split_once(": ")
            .context("Missing Mac output path")?
            .1,
    )?;
    hook(
        "kept_icon",
        &block("if output == 'app' and not icon", "    disposable_work")?
            .replace("output == 'app' and ", ""),
    )?;
    hook("cleanable", block("disposable_work =", "    if output")?)?;
    hook(
        "announce",
        block("if stand_in:", "    # the game language")?,
    )?;
    hook(
        "languages",
        block("control, have_langs, lang =", "    patched =")?,
    )?;
    hook("rewrite", block("patched = work", "    chain_header")?)?;
    hook("chain", line("chain_header(")?)?;
    hook(
        "prepare",
        "provisional_prep(py, repo, env, logs, g)\nfacts['rom'] = Path(str(rfs.source(game))).exists()",
    )?;
    hook(
        "heap",
        &block("if _has_rom and plan['heap']", "\n    _has_rom")?
            .replace("_has_rom and plan['heap'] and ", ""),
    )?;
    hook(
        "rom",
        "facts['rom'] = _has_rom = Path(str(rfs.source(game))).exists()",
    )?;
    hook(
        "capture_nro",
        &format!(
            "{}\n{}",
            line("nro_dir =")?.trim(),
            line("g = capture_nro(")?.trim()
        ),
    )?;
    hook(
        "check_single",
        "if not g.get('programs', ''): warn_unmatched_exefs_patches(exefs_spec, [patched], [game / 'ExeFS'])",
    )?;
    hook("nro_env", line("if nd :=")?)?;
    hook(
        "probe_region",
        "facts['region'] = bool(pg.has_va(game / 'ExeFS') and not region_checked(g, patched, mac) and apple_silicon())",
    )?;
    hook("region", line("g = region_check(")?)?;
    hook(
        "glslc",
        &format!(
            "{}\n    facts['observed'] = observed_glslc is not None",
            block("observed_glslc =", " if glslc else None")?
        ),
    )?;
    hook(
        "probe_gl",
        "gl_want = capture_wanted(g, 'gl')\nfacts['wanted'] = bool(gl_want)\nfacts['hybrid'] = bool(gl_want or glslc_log_saw_gl_shaders(logs / 'glslc_capture.log'))",
    )?;
    hook("add_hybrid", "nvn_gl = True\nPROG.add(2)")?;
    hook(
        "probe_ue",
        "facts['dlc_ue'] = bool(_dlc_has_ue_archives(dlc_roms, game / 'ExeFS/main', repo))",
    )?;
    hook("add_ue", "PROG.add(1)")?;
    hook("decode_ue", block("decode_ue_shaders(", "    sh =")?)?;
    hook("overlays", line("overlay_mods =")?)?;
    hook("shaderless", block("ios = sh\n", "    elif")?)?;
    hook(
        "capture_layer",
        "cap = capture_shaders(repo, game, patched, work, env, logs, g, api)",
    )?;
    hook(
        "seed_layer",
        "folder = game / (api + '_capture')\ncap = folder if folder.is_dir() else None",
    )?;
    hook(
        "vk",
        block("rom_root = rfs.source(game) if _has_rom", "    elif")?,
    )?;
    hook(
        "gl_inputs",
        &format!(
            "{}\n        facts.update(rom=has_romfs, captured=bool(cap))",
            block("has_romfs = Path(", "        try:")?
        ),
    )?;
    let gl = line("ios = build_gl_shaders(")?.trim();
    hook("gl", gl)?;
    hook(
        "try_gl",
        &format!(
            r#"try:
    {gl}
except BuildError as error:
    gl_error = error
    facts.update(failed=True, retry=bool(apple_silicon()))
else:
    facts['retry'] = bool(apple_silicon() and gl_table_only_main(ios / 'gl/gl_shaders.tsv'))"#
        ),
    )?;
    hook("raise_gl", "raise gl_error")?;
    hook("offline_failed", line("say('offline GLSL")?)?;
    hook("only_main", line("say('only embedded")?)?;
    hook("add_capture", "PROG.add(1)")?;
    hook(
        "retry_gl",
        line("ios = build_gl_shaders(py, repo, roots +")?,
    )?;
    hook(
        "seed",
        &format!(
            "{}\n        facts['decoder'] = bool(oodle)",
            block("g, ios = _seed_hooks", "\n    else:")?
        ),
    )?;
    hook(
        "clear_seed",
        "_seed_hooks.clear_resplit_shader_pkg(sh, g=g, work=work)",
    )?;
    hook(
        "dlc_decoder",
        &block("dlc_src =", "\n        oodle =")?
            .replace("needs_oodle = True", "facts['decoder'] = True"),
    )?;
    hook(
        "decoder",
        block("oodle = (lambda:", " if trinity_refresh_matched")?,
    )?;
    hook(
        "mapped",
        "facts['mapped'] = g.table('shader_map.tsv').is_file()",
    )?;
    hook(
        "working_profile",
        block("pdir = Path(", "\n        def derive_shader_tables")?,
    )?;
    hook(
        "derive_hooks",
        &block("def derive_shader_tables", "        pkey =")?
            .replace(" if not write_tables else None", ""),
    )?;
    hook("split", line("pkey = split_shaders(")?)?;
    hook("coverage", "check_glslc_coverage(observed_glslc, g)")?;
    hook("seen", block("seen = seen_keys(", " if seen_shaders")?)?;
    hook("build", line("ios = build_shaders(")?)?;
    hook(
        "capture_hybrid",
        block("mac_out = ios", "            if own")?,
    )?;
    hook(
        "record",
        block(
            "if not record_gl_capture(",
            "\n            build_gl_shaders",
        )?,
    )?;
    hook(
        "translate_hybrid",
        line("build_gl_shaders(py, repo, [cap]")?,
    )?;
    hook(
        "environment",
        block("motion = MOTION", "    def make_trinity_overlay")?,
    )?;
    hook(
        "overlay_hook",
        &block("def make_trinity_overlay", "    romfs = packed")?
            .replace("gfx == 'nvn' and oodle and ", ""),
    )?;
    hook("romfs", block("romfs = packed_romfs", "    discovered =")?)?;
    hook(
        "check_programs",
        "facts['programs'] = bool(g.get('programs', ''))",
    )?;
    hook("discover", block("b, u = picks[", "\n    nvn_runtime =")?)?;
    hook(
        "runtime",
        block("nvn_runtime = (py,", " if plan['runtime']")?,
    )?;
    hook(
        "siblings",
        block("programs = other_programs(", " if plan['siblings']")?,
    )?;
    hook(
        "check_siblings",
        &block("if exefs_spec and g.get(", "\n    g = finalize")?.replace("exefs_spec and ", ""),
    )?;
    hook(
        "finalize",
        block("g = finalize_provisional", "    host, font =")?,
    )?;
    hook("host", line("host, font =")?)?;
    hook("cleanup", line("rmtree(work / 'tmp')")?)?;
    hook("persist_child", line("jit, None, control, icon")?)?;
    hook(
        "app_child",
        line("return {'tid': app, 'profile': g.id, 'profile_dir': g.dir.parent, 'patched'")?,
    )?;
    hook(
        "run_child",
        block(
            "return {'tid': app, 'profile': g.id, 'profile_dir': g.dir.parent, 'work'",
            "\n    programs =",
        )?,
    )?;
    hook(
        "app",
        block("if not icon: _seed_hooks", "        if (out_ipa")?,
    )?;
    hook(
        "save",
        &block("if (out_ipa /", "        rmtree")?.replace(" and raw_input is not None", ""),
    )?;
    hook("persist", line("jit, programs, control, icon")?)?;
    hook(
        "app_done",
        block("say(f'done: {out_ipa}", "\n    if output")?,
    )?;
    hook("run", block("child_runs = programs", "        rmtree")?)?;
    hook(
        "child_commands",
        block("child_parts = {}", "        _persist")?,
    )?;
    hook("run_done", block("if programs: cmd =", "\n        return")?)?;
    output.push_str(
        "                case _: raise BuildError(f'Unknown Mac build operation: {op}')\n\n",
    );
    let digest = crate::hash(include_bytes!("../../packer/src/driver_stages.rs"));
    writeln!(output, "# feo driver stages {digest}")?;
    driver.replace_range(start..end, &output);
    Ok(())
}
