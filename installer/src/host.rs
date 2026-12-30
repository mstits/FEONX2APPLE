use super::*;
use regex::Regex;

// Pinned before any rewrite, including headers consumed by multiple call sites.
const PINS: &[(&str, &str)] = &[
    (
        "gfx/nvn/nvn_arch_trim.c",
        "5caa8f846066c6f4dfa68c56c47c0ac55f55d24e2a4576db38e81f139d7c3bdc",
    ),
    (
        "gfx/tex/nvn_fmt_mtl.c",
        "3da6ccc395bfab3c652db10b86a5d7c3b22a8ccc55f734096ad7427cc0784b1d",
    ),
    (
        "gfx/tex/nvn_deswizzle_gpu.m",
        "20c46528eac446e577bae50158afa397d1db14e1c72426e2b7991af7fac76b7a",
    ),
    (
        "host/Makefile",
        "686511b26914560abd7d32b6608474d1d991047861240275146e1a0b953bbe17",
    ),
    (
        "host/romfs_image.h",
        "ecdf8f4f307f5884bce58aec9d4bcc4d859a8b690eb98816fb3382f7b2fa9333",
    ),
    (
        "host/front_mac_present.h",
        "d58f7f576aef0348f978134c8697bc4232d7f39528170004bdb3294c89d8157d",
    ),
    (
        "host/motion_fusion.h",
        "caac0cc3a56ed28118fff165f2eb21ae266adf3ef1d7c99a7ff4134af22cb233",
    ),
    (
        "host/stick_deadzone.h",
        "3351f67e2a6f225d3347e26c19ec65456201488c72d94139bd206a5073dbe454",
    ),
    (
        "gfx/nvn/nvn_tex.c",
        "19d90322b16101858887a908586aee01369c966dfc3edb95e36a135ea167b3cd",
    ),
    (
        "gfx/tex/nvn_deswizzle.c",
        "58dea01b1f308ead23a72fca24af3a9cb07649cc414f83420ae720bf8b02cf02",
    ),
];
fn replace(text: &mut String, old: &str, new: &str) -> Result<()> {
    ensure!(
        text.matches(old).count() == 1,
        "Expected one match for {old}"
    );
    *text = text.replacen(old, new, 1);
    Ok(())
}
fn section(text: &mut String, start: &str, after: &str, new: &str) -> Result<()> {
    let a = text
        .find(start)
        .with_context(|| format!("Missing {start}"))?;
    let b = a + text[a..]
        .find(after)
        .with_context(|| format!("Missing {after}"))?;
    text.replace_range(a..b, new);
    Ok(())
}
fn redirect(path: &Path, names: &[&str], suffix: &str) -> Result<()> {
    let mut text = fs::read_to_string(path)?;
    for name in names {
        let re = Regex::new(&format!(
            r"(?m)^static inline ([^\n{{]*?\b{name}\([^\n{{]*\)) \{{"
        ))?;
        let captures = re
            .captures(&text)
            .with_context(|| format!("Missing {name}"))?;
        let m = captures.get(0).unwrap();
        let mut depth = 1;
        let end = text.as_bytes()[m.end()..]
            .iter()
            .position(|c| {
                match c {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
            .context("Unclosed inline function")?;
        text.replace_range(
            m.start()..m.end() + end + 1,
            &format!("extern {};", &captures[1]),
        );
    }
    text.push_str(suffix);
    fs::write(path, text)?;
    Ok(())
}
fn patch_packer(tree: &Path, cpu: &str) -> Result<()> {
    let folder = tree.join("dm/mac");
    let file = folder.join("pack_app.py");
    let mut text = pinned(
        &file,
        "27ef9d503ff0e65b5b3642dcbe4a2dbcf050ddc22ace32f3f31b51cacdebe613",
    )?;
    section(&mut text, "def launcher_sources()", "def icon_png(", "")?;
    section(
        &mut text,
        "        clang = Path(run(",
        "        sdk = Path(run(",
        "",
    )?;
    section(
        &mut text,
        "        if not clang.is_file()",
        "        codesign = shutil.which(",
        "",
    )?;
    replace(&mut text, "*launcher_sources(),", "HERE / 'feo-runner',")?;
    replace(&mut text, " + swift_sources()", "")?;
    section(
        &mut text,
        "'tools': [[str(c),",
        "str(sdk), run(",
        "'tools': [",
    )?;
    replace(
        &mut text,
        "build_launcher(mac / EXE, minos, clang, swiftc, sdk)",
        "shutil.copy(HERE / 'feo-runner', mac / EXE)",
    )?;
    section(
        &mut text,
        "        if runtime_python:\n",
        "        # --program:",
        "        if runtime_python: raise SystemExit('FEONX2APPLE uses offline shader builds only')\n",
    )?;
    fs::write(file, text)?;
    // Prebuild the game entry point once. Every game pack hashes the same
    // binary in its reuse key and copies it into the signed application.
    run(Command::new("cargo")
        .env("MACOSX_DEPLOYMENT_TARGET", "26.6")
        .args([
            "rustc",
            "--release",
            "--locked",
            "-p",
            "feo-runner",
            "--",
            "-C",
        ])
        .arg(format!("target-cpu={cpu}")))?;
    fs::copy("target/release/feo-runner", folder.join("feo-runner"))?;
    Ok(())
}
pub fn prepare(tree: &Path, cpu: &str) -> Result<()> {
    let host = tree.join("dm/host");
    for &(file, digest) in PINS {
        pinned(&tree.join("dm").join(file), digest)?;
    }
    for unit in PARTS {
        adapt(tree, unit).with_context(|| format!("Adapting {unit}"))?;
    }
    patch_packer(tree, cpu)?;
    redirect(
        &host.join("front_mac_present.h"),
        &[
            "front_mac_drawable_scale",
            "front_mac_composited_mode",
            "front_mac_layer_opaque",
            "front_mac_layer_opaque_why",
            "front_mac_screen_match_mode",
            "front_mac_keep_vrr",
            "front_mac_window_top",
            "front_mac_want_fullscreen",
            "front_mac_present_queue_mode",
            "front_mac_present_queue_want",
            "front_mac_pick_screen",
        ],
        "",
    )?;
    redirect(
        &host.join("motion_fusion.h"),
        &["motion_update", "motion_rest_update", "motion_lag_add"],
        r#"
_Static_assert(sizeof(motion_map) == 32 && sizeof(motion_state) == 76 &&
               sizeof(motion_rest) == 136 && sizeof(motion_lag) == 144,
               "Unexpected controller ABI");
"#,
    )?;
    redirect(
        &host.join("stick_deadzone.h"),
        &["stick_deadzone_apply_f"],
        "",
    )?;
    let header = host.join("romfs_image.h");
    let mut text = fs::read_to_string(&header)?;
    for (a, b, code) in [
        (
            "    if (memcmp(f.magic,",
            "    if (out_footer) *out_footer = f;",
            r#"
    extern int feo_trailer(const void *, uint64_t, uint64_t);
    if (!feo_trailer(&f, base_end, footer_off)) { errno = EINVAL; return 0; }
"#,
        ),
        (
            "    uint64_t pool = isz",
            "    m->fd = fd;",
            r#"
    extern int feo_index(const void *, size_t, size_t, uint64_t, uint64_t *);
    errno = EINVAL;
    if (!feo_index(m->e, (size_t)isz, n, ioff, &m->damaged)) goto bad;
"#,
        ),
    ] {
        let start = text.find(a).context("Missing archive validator")?;
        let end = text[start..].find(b).context("Missing validator end")? + start;
        text.insert_str(end, "#endif\n");
        text.insert_str(start, &format!("#ifdef FEO_HOST\n{code}#else\n"));
    }
    fs::write(header, text)?;
    let lib = host.join("libfeo.a");
    run(Command::new("rustc")
        .args([
            "--edition=2024",
            "--crate-name=feo",
            "--crate-type=staticlib",
            "-Copt-level=3",
            "-Cpanic=abort",
            "-Ccodegen-units=1",
        ])
        .arg(format!("-Ctarget-cpu={cpu}"))
        .args(["native/lib.rs", "-o"])
        .arg(&lib))?;
    let archive = format!("feo-{}.a", &hash(&fs::read(&lib)?)[..24]);
    fs::rename(lib, host.join(&archive))?;
    fs::write(tree.join(".feo-library"), format!("{archive}\n"))?;
    let path = host.join("Makefile");
    let mut text = fs::read_to_string(&path)?;
    replace(
        &mut text,
        "HOST_SRC = $(SRC) $(GFX)",
        "HOST_SRC = $(SRC) $(filter-out ../gfx/nvn/nvn_tex.c ../gfx/tex/nvn_deswizzle.c ../gfx/nvn/nvn_arch_trim.c ../gfx/tex/nvn_fmt_mtl.c,$(GFX))",
    )?;
    replace(
        &mut text,
        "HOST_CFLAGS = $(CFLAGS)",
        &format!("HOST_CFLAGS = $(CFLAGS) -DFEO_HOST -mcpu={cpu}"),
    )?;
    replace(
        &mut text,
        "HOST_CXXFLAGS = $(CFLAGS)",
        &format!("HOST_CXXFLAGS = $(CFLAGS) -mcpu={cpu}"),
    )?;
    replace(
        &mut text,
        "$(UNIVERSAL_BIN): $(HOST_OBJ)",
        &format!("$(UNIVERSAL_BIN): $(HOST_OBJ) {archive}"),
    )?;
    replace(
        &mut text,
        "-lc++ $(HOST_FRAMEWORKS)",
        &format!("{archive} -Wl,-dead_strip -lc++ $(HOST_FRAMEWORKS)"),
    )?;
    fs::write(path, text)?;
    Ok(())
}
