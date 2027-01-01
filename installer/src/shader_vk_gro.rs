//! The GRO reader still streams ZIP members through the archive abstraction.
//! Run the bounded SMOL-V decoder in a separate process, just as before.
//! The private export no longer compiles a temporary C++ binary per archive.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const GRO: &str = "596defcc1273ee8637dc8decfc956c1b3af24666d70a8ac8a1f3b606916052de";
const DECODER: &str = "96cb5a58a5df9de5a62f988672f146272381e55f2be2d4201ff5d4a2446d116f";

pub(crate) fn apply(tools: &Path) -> Result<()> {
    let path = tools.join("vk_gro.py");
    let decoder = tools.join("smolv/decode.cpp");
    let script = crate::pinned(&path, GRO)?;
    crate::pinned(&decoder, DECODER)?;

    let (imports, rest) = script.split_once("SMOLV = ").context("SMOL-V path")?;
    let (interface, body) = rest
        .split_once("    with tempfile.TemporaryDirectory(")
        .context("SMOL-V compiler")?;
    let (_, helpers) = interface.split_once('\n').context("SMOL-V limits")?;
    let (_, reader) = body
        .split_once("        with (open(path,")
        .context("GRO reader")?;
    ensure!(
        reader.matches("Popen([decoder],").count() == 1,
        "Unexpected GRO helper"
    );
    // layer_tool_files hashes this module. Include the Rust decoder in
    // that fingerprint independently of the shader transformation dylib.
    let revision = crate::hash(include_bytes!("../../packer/src/smolv.rs"));
    let imports = imports.replace("import tempfile\n", "");
    let mut staged = format!(
        "{imports}_FEO_PACK = Path(__file__).resolve().parents[2] / 'mac/feo-pack'\n_FEO_SMOLV_REVISION = '{revision}'\n{helpers}    with (open(path,"
    );
    for (line, text) in reader.lines().enumerate() {
        let text = if line == 0 || text.is_empty() {
            text
        } else {
            text.strip_prefix("    ")
                .context("GRO reader indentation")?
        };
        staged.push_str(&text.replace("Popen([decoder],", "Popen([_FEO_PACK, 'smolv'],"));
        staged.push('\n');
    }
    fs::write(path, staged)?;
    // Keep the upstream third-party SMOL-V source and license intact.
    fs::remove_file(decoder)?;
    Ok(())
}

#[test]
#[ignore = "requires the pinned Vulkan archive reader"]
fn pinned_reader() -> Result<()> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/dm/gfx/tools");
    let tmp = tempfile::tempdir()?;
    let tools = tmp.path();
    let reader = tools.join("vk_gro.py");
    let helper = tools.join("smolv/decode.cpp");
    fs::create_dir(tools.join("smolv"))?;
    fs::copy(source.join("vk_gro.py"), &reader)?;
    fs::write(&helper, "unexpected revision")?;
    assert!(apply(tools).is_err());
    assert_eq!(fs::read(&reader)?, fs::read(source.join("vk_gro.py"))?);
    fs::copy(source.join("smolv/decode.cpp"), &helper)?;
    apply(tools)?;
    let script = fs::read_to_string(&reader)?;
    assert!(!helper.exists());
    assert!(!script.contains("clang++") && script.contains("[_FEO_PACK, 'smolv']"));
    assert!(apply(tools).is_err());
    Ok(())
}
