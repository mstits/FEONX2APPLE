//! Redirect only the staged host header recipes. The checkout remains intact.
use anyhow::{Result, ensure};
use std::{fs, path::Path, process::Command};

// The exported test Makefiles share the host compiler. Resolve a relative
// output from host/tests before changing to the host source directory.
fn test_recipes(tree: &Path) -> Result<()> {
    for (name, old, new) in [
        (
            "dm/host/tests/Makefile",
            "$(B)/arm32_bridges_gen.h: ../../tools/gen_arm32_bridges.py $(wildcard ../hle_*.c) | $(B)\n\t\"$(PYTHON)\" ../../tools/gen_arm32_bridges.py $@",
            "$(B)/arm32_bridges_gen.h: ../feo-compile $(wildcard ../hle_*.c) | $(B)\n\tcd .. && ./feo-compile arm32 \"$(if $(filter /%,$@),,tests/)$@\"",
        ),
        (
            "dm/gfx/tests/Makefile",
            "$(MSL_H): $(wildcard ../msl/*.metal) ../tools/host_msl.py host_msl_force",
            "$(MSL_H): $(wildcard ../msl/*.metal) ../../host/feo-compile host_msl_force",
        ),
    ] {
        let path = tree.join(name);
        ensure!(path.symlink_metadata()?.is_file(), "Missing {name}");
        let text = fs::read_to_string(&path)?;
        ensure!(
            text.matches(old).count() == 1,
            "Unexpected generator rule in {name}"
        );
        fs::write(path, text.replacen(old, new, 1))?;
    }
    Ok(())
}

pub fn apply(tree: &Path, cpu: &str) -> Result<()> {
    let host = tree.join("dm/host");
    let makefile = host.join("Makefile");
    ensure!(
        host.symlink_metadata()?.is_dir() && makefile.symlink_metadata()?.is_file(),
        "Missing host Makefile"
    );
    let mut text = fs::read_to_string(&makefile)?;
    for (old, new) in [
        ("(dm/gfx/tools/host_msl.py;", "(feo-compile metal;"),
        (
            r#""$(PYTHON)" ../games/game.py link $(GAME)"#,
            "./feo-compile link $(GAME)",
        ),
        (
            "$(GAME_PROFILE): $(GAME_DIR)/game.tsv ../games/game.py FORCE",
            "$(GAME_PROFILE): $(GAME_DIR)/game.tsv feo-compile FORCE",
        ),
        (
            r#"@"$(PYTHON)" ../games/game.py profile $(GAME) $@"#,
            "@./feo-compile profile $(GAME) $@",
        ),
        (
            "$(ARM32_BRIDGES_H): ../tools/gen_arm32_bridges.py ",
            "$(ARM32_BRIDGES_H): feo-compile ",
        ),
        (
            "\t\"$(PYTHON)\" ../tools/gen_arm32_bridges.py $@",
            "\t./feo-compile arm32 $@",
        ),
        (
            "$(MSL_H): $(MSL_SRC) ../gfx/tools/host_msl.py FORCE",
            "$(MSL_H): $(MSL_SRC) feo-compile FORCE",
        ),
        (
            "\t\"$(PYTHON)\" ../gfx/tools/host_msl.py --sdk ",
            "\t./feo-compile metal --sdk ",
        ),
    ] {
        ensure!(
            text.matches(old).count() == 1,
            "Unexpected host generator recipe {old}"
        );
        text = text.replacen(old, new, 1);
    }
    test_recipes(tree)?;
    let dest = host.join("feo-compile");
    ensure!(
        dest.symlink_metadata().is_err(),
        "Host compiler destination is occupied"
    );
    crate::run(
        Command::new("cargo")
            .args([
                "rustc",
                "--release",
                "--locked",
                "-p",
                "feo-install",
                "--bin",
                "feo-compile",
                "--",
            ])
            .arg(format!("-Ctarget-cpu={cpu}")),
    )?;
    fs::copy("target/release/feo-compile", dest)?;
    fs::write(makefile, text)?;
    Ok(())
}
