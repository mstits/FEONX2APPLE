//! Redirect only the staged host header recipes. The checkout remains intact.
use anyhow::{Result, ensure};
use std::{fs, path::Path, process::Command};

pub fn apply(tree: &Path, cpu: &str) -> Result<()> {
    let host = tree.join("dm/host");
    let makefile = host.join("Makefile");
    ensure!(
        host.symlink_metadata()?.is_dir() && makefile.symlink_metadata()?.is_file(),
        "Missing host Makefile"
    );
    let mut text = fs::read_to_string(&makefile)?;
    for (old, new) in [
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
