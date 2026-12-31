//! Install the module rewriter only in the disposable Mac export. Python
//! still handles the remaining relocation, symbol and code emission passes.
use crate::{changed_runs, guest_order, guest_registers, hash, module_load, module_unwind, pinned};
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const REWRITE: &str = "dm/tools/patch_nso.py";
const UNWIND: &str = "dm/tools/nso_code.py";

fn bridge(script: &mut String, anchor: &str, revision: &str) -> Result<()> {
    let pos = script
        .find(anchor)
        .context("Missing module import anchor")?;
    ensure!(
        script.matches(anchor).count() == 1,
        "Ambiguous module imports"
    );
    script.insert_str(
        pos,
        &format!(
            r#"import subprocess
from pathlib import Path
_FEO_PACK = Path(__file__).resolve().parents[1] / 'mac/feo-pack'
_FEO_MODULE_REVISION = '{revision}'
"#
        ),
    );
    Ok(())
}

fn compose(tree: &Path) -> Result<(String, String)> {
    let mut script = pinned(
        &tree.join(REWRITE),
        "07badb70450abe5eab659e3f26ec18b5dc04d2ec7bfd1e514423bd2eb51fb329",
    )?;
    let mut unwind = pinned(
        &tree.join(UNWIND),
        "ef1fca7a9d7454fc408d15245beadab86874129efed5e30def4a049dcb84f775",
    )?;
    module_unwind::adapt(&mut unwind)?;
    module_unwind::adapt_rewriter(&mut script)?;
    module_load::adapt(&mut script)?;
    guest_order::adapt(&mut script)?;
    crate::frame_plan::adapt(&mut script)?;
    guest_registers::adapt(&mut script)?;
    changed_runs::adapt(&mut script)?;
    crate::module_info::adapt(&mut script)?;
    // Both rewrite() and the per-module build_src manifest fingerprint the
    // installed scripts. Include the Rust passes in both cache decisions.
    let revision = hash(
        concat!(
            include_str!("../../Cargo.lock"),
            include_str!("../../packer/Cargo.toml"),
            include_str!("../../packer/src/module_load.rs"),
            include_str!("../../packer/src/module_info.rs"),
            include_str!("../../packer/src/frame_plan.rs"),
            include_str!("../../packer/src/driver_modules.rs"),
            include_str!("../../packer/src/rewrite_plan.rs"),
            include_str!("../../packer/src/regular.rs"),
            include_str!("../../packer/src/module_unwind.rs"),
            include_str!("../../packer/src/guest_order.rs"),
            include_str!("../../packer/src/guest_registers.rs"),
            include_str!("../../packer/src/changed_runs.rs"),
        )
        .as_bytes(),
    );
    bridge(&mut script, "import struct, re, sys, os, glob", &revision)?;
    bridge(&mut unwind, "\nDATA_MIN = 0x1000", &revision)?;
    Ok((script, unwind))
}
pub(crate) fn apply(tree: &Path) -> Result<()> {
    let (script, unwind) = compose(tree)?;
    fs::write(tree.join(REWRITE), script)?;
    fs::write(tree.join(UNWIND), unwind)?;
    Ok(())
}

#[test]
#[ignore = "requires the pinned checkout and Python 3.14"]
fn compose_rewriter() -> Result<()> {
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine");
    let (script, unwind) = compose(&tree)?;
    let dir = tempfile::tempdir()?;
    for (name, code) in [("patch_nso.py", script), ("nso_code.py", unwind)] {
        let file = dir.path().join(name);
        fs::write(&file, code)?;
        crate::run(
            std::process::Command::new("python3.14")
                .args(["-I", "-B", "-m", "py_compile"])
                .arg(file),
        )?;
    }
    Ok(())
}
