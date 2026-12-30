use super::*;
use regex::Regex;

// Pinned before any rewrite, including headers consumed by multiple call sites.
const PINS: &[(&str, &str)] = &[
    (
        "gfx/hle_nv.c",
        "d97120849563d68fe6609e75668a679b0d7b13cfda2493e8b34c404f71fc7f41",
    ),
    (
        "host/hle_nvdrv.c",
        "a3dee3d64ffeb1cd9335e2c0fb50d8a7b0d4aecafb758993b24b1aa552aa7dd2",
    ),
    (
        "host/hle.h",
        "312dd610f13f06a8cb0e5dca54ba7fbf72297d27862d7e7e869b7a2ee719fdb3",
    ),
    (
        "host/registration.h",
        "41414bfd8a7b6005d5d4db3c7720c72a5bf7b08206e0a6d0b8a0adb1a0745a2e",
    ),
    (
        "host/thread.c",
        "253a957919a811a3bd917f8510174367cd2a7a5cdfe426f9f79898b187049d09",
    ),
    (
        "host/entry.S",
        "2e1327750cdf6e24feea4a6b3a52040279d6813b23d7a2b707ca85377f756cd0",
    ),
    (
        "host/hle_account_users.c",
        "60940b960f0134acec5724f6606960e26d3fb554db03459a2f7d10efa41cc4f2",
    ),
    (
        "host/account_users.h",
        "780c73b1e89e7ce91e58c85059f584f2022ba264d4dc59133c5c85a34600e107",
    ),
    (
        "host/memstat.m",
        "cf474c6a1b9c2a2d6994e3791badff72c97565659fa957a9e962d44409fac1ef",
    ),
    (
        "host/dm.h",
        "90efc845b4086ec77a07a6e8799882953a57f4e1dd3bffb3a9710047429d7ce0",
    ),
    (
        "host/hle_haptics.c",
        "8808df05fd4c211eae5ac56c7a016df0f413bc8272d44d721a43052678618ce3",
    ),
    (
        "host/hle_haptics.h",
        "42f74969d8dcd0113fd34218d251b4b3b6326bba9160fc8d3b6064bb1c4a2070",
    ),
    (
        "host/dm_input.h",
        "e4af2b61cd57a52f36b2f647df6d1aebb385a792b3d89eeb7fca118ff2087f1b",
    ),
    (
        "gfx/nvn/nvn_capture.c",
        "84d908008dfeae1bc84f8a6711279fdaad0a1134648c649e7a28a3d6c8d228ed",
    ),
    (
        "gfx/nvn/nvn_capture.h",
        "12d11ecf5aafd233b47bf441f95dfb046119504cec914b98ccfc3e69e1600a5c",
    ),
    (
        "gfx/nvn/nvn_obj.h",
        "3d284ca8cf516bf55c38adc81fe2491b5c0acd344df76472a76cad5d96356db9",
    ),
    (
        "gfx/nvn/nvn_accel.h",
        "4301609b9ba62b4d13819076be7d8700643dfc04ca44e54cf6defdc3b86bc389",
    ),
    (
        "gfx/nvn/nvn_raytrace.h",
        "d7775219accedf35ba836bc99f48dde100cf8b204b2fba68c4f223cbdfe0839d",
    ),
    (
        "host/sysprof.m",
        "665ebe157bd77c2f46d9a05a8e38128707621107941baf3a25f9a563648d6ed0",
    ),
    (
        "host/sysprof.h",
        "2ac4a128bc976950470ec93640507e6e512cdb54c9b0edc29567cd4b2c12dc2b",
    ),
    (
        "host/audio_input.c",
        "c8df2fe973b949694fae149c869de8392cb74840e91902d4d96854be1f61b859",
    ),
    (
        "gfx/nvn/msl_mount.c",
        "6d6c932279247686efafb7d7dc86dd193e46ea36ce200526d7fad228321c9cf0",
    ),
    (
        "gfx/nvn/msl_image.h",
        "f108e556b37d2a1ecdbae330f6fc3cda0964e48311a87f4188d57bed2450a9aa",
    ),
    (
        "gfx/msl_mount.h",
        "39c53a3d4ed62f426cb31c464eb0a0ff7db00b32c1e0a68663c1d920e3998288",
    ),
    (
        "host/game_profile.c",
        "5d9e718b206aceaaf1e6993de0c4be2a01be9b092e5084c8350c753dd599719b",
    ),
    (
        "host/game_profile.h",
        "e8a9d7d96e71129c6966e269c65db467492185a6c9e7a1da5276fab7b4554f5d",
    ),
    (
        "host/save_sync_apple.m",
        "4939298f8cd047510f2a97be722959bacc41ec08332aa8f9a8e0d5fa3b2419db",
    ),
    (
        "host/audio_input_mac.m",
        "0d107271e53e1307cd1e716ec7633887829ca543fa0c9ce570b3523aa3a294a8",
    ),
    (
        "host/audio_input_dualsense_mac.m",
        "b47af78dc214df8e0da5314d046cf0e1577d7f4ec0be1433c4b4129eb74d8108",
    ),
    (
        "host/audio_input.h",
        "492d6bde44b6e4c475cd5c205dcae959f7c4a10ac57a8e2fc00f2ee1a5c5828c",
    ),
    (
        "host/audio_input_dualsense.h",
        "de215abe331152be3e0cd5527858aeb72dfe48bcf640d4c9ac6e649e15db88bb",
    ),
    (
        "gfx/nvn/nvn_gpuarchiver.h",
        "cd051c0da4178f68ca48950ccca015c3277d216274b80b77c78223f32e91701a",
    ),
    (
        "gfx/nvn/nvn_gpuarchiver.m",
        "5d89523062c315b6cc251fb46245b6b8e7f6ea4e21339ea3447ce8c6c4dee9a3",
    ),
    (
        "gfx/tex/nvn_deswizzle_gpu.h",
        "f28e0c2adf61aed17401e6f2b566c48c7d6e081ea29513a7dc16dd93f78da319",
    ),
    (
        "host/dualsense_mic_mac.c",
        "dcf77e7483c2f24ab84e17f435657131e16196e230c6096888e84611b51d14d9",
    ),
    (
        "host/dualsense_mic.h",
        "e1e195d4d884410439522bab90c96876f16bea4db7a568fe4eaabd3e1a99ebb4",
    ),
    (
        "host/session_events.c",
        "75016daf66ffe34fd4d2ca1ddcce19f59ad97ef9e5940a058a7a41b8891cf65f",
    ),
    (
        "host/session_events.h",
        "82db04fb8c85a0eac88572c09ffd7a813ad209116547b8ec55d0bb98fd6a9bfb",
    ),
    (
        "gfx/nvn/host_msl.h",
        "901360ea51b12bbceabcae5fae23fb1ba1920fbc795bad36d456b6bf8e733103",
    ),
    (
        "gfx/nvn/host_msl.m",
        "7838a2bb0096e8597fd3b07714c0d582c9381fb9a6663d836063bbafd67f84ac",
    ),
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
    let path = tree.join("scripts/pack_nup.py");
    let mut package = pinned(
        &path,
        "a929bc4cd6a3035ecbb6019a81960ef272beba75178af58cd0d0f98daadf6839",
    )?;
    // The existing survey selects packages. Send only selection and identity
    // across the boundary. The packer reopens and validates each input.
    for (from, to, body) in [
        (
            "def romfs_bytes(n, k, base):",
            "\ndef require_code(k):",
            r#"def _feo_run(mode, dst, args):
    import subprocess
    cmd = [Path(__file__).resolve().parents[1] / 'dm/mac/feo-pack', mode, dst, *args]
    try:
        result = subprocess.run(cmd, capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e:
        raise Error(str(e)) from e
    value = result.stdout.strip()
    if mode in ('nup-size', 'nup-survey') and not result.returncode and value.isdecimal(): return int(value)
    if result.returncode or value not in ('packed', 'kept', 'verified'):
        raise Error(result.stderr.strip() or 'NUP extraction failed')
    return value

def _feo_unpack(mode, dst, ks, siblings=None):
    groups, args = [('-', ks)], []
    if siblings is not None: groups.extend(siblings.items())
    for scope, layers in groups:
        for k in layers:
            args.extend([k.nup.path, str(k.index), '1' if k.partial else '0', k.nup.toc_sha.hex()])
            if siblings is not None: args.append(str(scope))
    return _feo_run(mode, dst, args)

def romfs_bytes(n, k, base):
    return _feo_unpack('nup-size', '-', romfs_of(k, base), sibling_romfs(n, k))

def survey(n, k, base, dst):
    return _feo_unpack('nup-survey', dst, romfs_of(k, base), sibling_romfs(n, k))
"#,
        ),
        (
            "def exefs(k, dst):",
            "\ndef localized(payload):",
            r#"def exefs(k, dst):
    _feo_unpack('nup-exefs', dst, [k])

def pack(ks, img, say=print, step=lambda s: None):
    step('checking the image' if img.is_file() else 'unpacking')
    return _feo_unpack('nup-romfs', img, ks)
"#,
        ),
        ("def removed_files(k):", "\ndef romfs_of(k, base):", ""),
        (
            "def pack_dlc(n, app, dlc, aoc, say=print):",
            "\ndef main():",
            r#"def pack_dlc(n, app, dlc, aoc, say=print):
    args = [str(n.aoc_base if n.aoc_base is not None else app + 0x1000)]
    groups = {}
    for k in dlc.values():
        groups.setdefault(k.nup, []).append(str(k.index))
    for source, indexes in groups.items():
        args.extend([source.path, source.toc_sha.hex(), ','.join(indexes)])
    _feo_run('nup-dlc', aoc, args)
"#,
        ),
    ] {
        let start = package.find(from).context("Missing NUP entry")?;
        let end = start + package[start..].find(to).context("Missing NUP boundary")?;
        package.replace_range(start..end, body);
    }
    fs::write(path, package)?;
    let folder = tree.join("dm/mac");
    let entry = tree.join("scripts/build_ipa_from_nsp.py");
    let mut driver = pinned(
        &entry,
        "eec1e259d8a906c51bd3fcb8f53c337b89c80c56f189e93aa250213c6008721d",
    )?;
    let survey = driver
        .find("def survey_nup(")
        .context("Missing NUP survey")?;
    let start = survey
        + driver[survey..]
            .find("    rows, seen =")
            .context("Missing NUP survey walk")?;
    let end = start
        + driver[start..]
            .find("\ndef check_aarch64(")
            .context("Missing NUP survey boundary")?;
    driver.replace_range(
        start..end,
        r#"    try:
        count = pack_nup.survey(n, k, base, out)
        pack_nup.control(k, out, pack_nup.app_package(n) if base is None else base, say=say)
        return count
    except pack_nup.Error as e: raise BuildError(str(e)) from e

"#,
    );
    // The validated per-machine host is independent of the game profile.
    let start = driver
        .find("\nHOST_DIRS = ")
        .context("Missing host inventory")?;
    let end = driver[start..]
        .find("\ndef boot_mac(")
        .context("Missing host boundary")?
        + start;
    driver.replace_range(
        start..end,
        r#"
def build_mac_host(repo, out, env, logs, g):
    run([repo / 'dm/mac/feo-pack', 'host', g.id, out], logs / 'mac_host_build.log', env=env)
    return out

"#,
    );
    replace(
        &mut driver,
        "run([py, repo / 'dm/games/settings.py', g.id, patched, control or game / 'control.nacp', settings,",
        "run([repo / 'dm/mac/feo-pack', 'settings', repo / 'dm/games/settings.tsv', g.dir / 'game.tsv', host.with_name('game_profile.tsv'), patched, control or game / 'control.nacp', settings,",
    )?;
    // The last step now invokes the native packer directly.
    replace(
        &mut driver,
        "cmd = [py, repo / 'dm/mac/pack_app.py', out,",
        "cmd = [repo / 'dm/mac/feo-pack', out,",
    )?;
    fs::write(entry, driver)?;
    for name in ["feo-runner", "feo-pack"] {
        run(Command::new("cargo")
            .env("MACOSX_DEPLOYMENT_TARGET", "26.6")
            .args(["rustc", "--release", "--locked", "-p", name, "--", "-C"])
            .arg(format!("target-cpu={cpu}")))?;
        fs::copy(Path::new("target/release").join(name), folder.join(name))?;
    }
    // Only this private staged export is pruned. The pinned checkout stays intact.
    for name in ["Launcher.swift", "launcher.c", "pack_app.py"] {
        fs::remove_file(folder.join(name))?;
    }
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
    // Generate the Metal sources and embedded library table before rustc.
    // The Makefile also rechecks these inputs on incremental builds.
    compiler::apply(tree, cpu)?;
    run(Command::new("make")
        .args(["-s", "host_msl"])
        .current_dir(&host))?;
    let table = host.join("gen/msl-macosx/host_msl_gen.rs");
    ensure!(
        table.symlink_metadata()?.is_file(),
        "Missing Metal library table"
    );
    let lib = host.join("libfeo.a");
    run(Command::new("rustc")
        .env("FEO_MSL_TABLE", &table)
        .args([
            "--cfg",
            "feo_host_msl",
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
    let mut excluded = Vec::new();
    for &file in EXCLUDED {
        ensure!(
            file == "host/audio_input_ios.m" || PINS.iter().any(|pin| pin.0 == file),
            "Missing source pin for {file}"
        );
        excluded.push(match file.strip_prefix("host/") {
            Some(leaf) => leaf.to_owned(),
            None => format!("../{file}"),
        });
    }
    replace(
        &mut text,
        "HOST_SRC = $(SRC) $(GFX)",
        &format!(
            "HOST_SRC = $(filter-out {},$(SRC) $(GFX))",
            excluded.join(" ")
        ),
    )?;
    replace(
        &mut text,
        "HOST_CFLAGS = $(CFLAGS)",
        &format!("HOST_CFLAGS = $(CFLAGS) -DFEO_HOST -DDM_GAME_PROFILE_IMPL -mcpu={cpu}"),
    )?;
    replace(
        &mut text,
        "HOST_CXXFLAGS = $(CFLAGS)",
        &format!("HOST_CXXFLAGS = $(CFLAGS) -DDM_GAME_PROFILE_IMPL -mcpu={cpu}"),
    )?;
    replace(
        &mut text,
        "$(UNIVERSAL_BIN): $(HOST_OBJ)",
        &format!("$(UNIVERSAL_BIN): $(HOST_OBJ) {archive}"),
    )?;
    replace(
        &mut text,
        "-lc++ $(HOST_FRAMEWORKS)",
        &format!(
            "{archive} {} -Wl,-dead_strip -lc++ $(HOST_FRAMEWORKS)",
            KERNELS
                .iter()
                .chain(REGISTRATIONS)
                .map(|name| format!("-Wl,-u,_{name}"))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    )?;
    fs::write(path, text)?;
    Ok(())
}
