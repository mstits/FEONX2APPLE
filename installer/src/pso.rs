//! Adapt the pinned offline Metal pipeline builder. Its run key includes the
//! Python script, so changes in Rust must invalidate the same quick-reuse path.
use crate::{hash, pinned, pso_archive, pso_batch, pso_identity, pso_keys, pso_pairs, pso_planner};
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const SOURCE: &str = "dm/gfx/tools/pso_offline.py";
const INPUT: &str = "9a7065cfb254ec0a1f2777a3e752d6ba529cc8fa7663da90285594c830f32120";
const BRIDGE: &str = r#"
_FEO_PACK = Path(__file__).resolve().parents[2] / 'mac/feo-pack'


def _feo_pso(mode, payload):
    data = json.dumps(payload, separators=(',', ':'), allow_nan=False, sort_keys=(mode == 'metal-jobs')).encode()
    with subprocess.Popen([_FEO_PACK, mode], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as command:
        output, error = command.communicate(data)
    if command.returncode:
        raise ValueError(error.decode('utf-8', 'replace').strip().removeprefix('Error: ') or mode + ' failed')
    return json.loads(output)


"#;

pub(crate) fn adapt_driver(driver: &mut String) -> Result<()> {
    let start = driver
        .find("MTL_ARCH_M = ")
        .context("Missing Metal probe")?;
    let end = start
        + driver[start..]
            .find("def has_mtl4a(")
            .context("Missing end of Metal probe")?;
    driver.replace_range(start..end, r#"def mac_gpu_arch(work, env, logs):
    try: return _feo_command(_FEO_PACK.parents[1] / 'host/feo-compile', 'gpu-architecture')
    except BuildError as e:
        raise BuildError(f'Cannot determine GPU architecture ({e}). Use --gpu to name it or none to skip the pipeline archive') from e


"#);
    Ok(())
}

fn compose(path: &Path) -> Result<String> {
    let mut script = pinned(path, INPUT)?;
    pso_pairs::adapt(&mut script).context("Reading pipeline inputs")?;
    pso_planner::adapt(&mut script).context("Planning Metal pipelines")?;
    pso_keys::adapt(&mut script).context("Writing pipeline lookup records")?;
    pso_archive::adapt(&mut script).context("Publishing Metal archives")?;
    pso_identity::adapt(&mut script).context("Computing Metal archive identities")?;
    pso_batch::adapt(&mut script).context("Planning Metal compiler retries")?;
    crate::metal_jobs::adapt(&mut script).context("Planning Metal prewarm jobs")?;
    crate::pso_build::adapt(&mut script).context("Scheduling Metal builds")?;
    crate::pso_records::adapt(&mut script).context("Publishing Metal prewarm records")?;
    crate::pso_compiler::adapt(&mut script).context("Compiling and merging Metal archives")?;
    crate::pso_worker::adapt(&mut script).context("Running Metal batch workers")?;
    crate::pso_libs::adapt(&mut script).context("Staging Metal libraries")?;
    crate::pso_warm::adapt(&mut script).context("Compiling Metal prewarm batches")?;
    crate::pso_export::adapt(&mut script).context("Publishing Metal exports")?;
    crate::pso_digest::adapt(&mut script).context("Hashing Metal libraries")?;
    crate::pso_tools::adapt(&mut script).context("Running Metal tools")?;
    crate::pso_prebuild::adapt(&mut script).context("Coordinating prewarm exports")?;
    crate::pso_targets::adapt(&mut script).context("Building Metal archive targets")?;
    crate::pso_config::adapt(&mut script).context("Parsing Metal pipeline options")?;
    let anchor = "def _say(msg):";
    ensure!(
        script.matches(anchor).count() == 1,
        "Missing Metal builder entry"
    );
    // Quick reuse covers the packer, including shared readers. Archive
    // publication also checks the index writer separately. An index format
    // change must not discard reusable Metal compiler pieces.
    let index = hash(
        concat!(
            include_str!("../../packer/src/pso_keys.rs"),
            include_str!("pso_keys.rs")
        )
        .as_bytes(),
    );
    let helper = format!(
        "{BRIDGE}# Rust pipeline inputs {} {} {} {}\n_FEO_INDEX = '{index}'\n\n",
        env!("FEO_PACK_INPUTS"),
        hash(include_bytes!("../../native/archive.rs")),
        hash(include_bytes!("../../native/romfs.rs")),
        hash(include_bytes!("../../shader/src/metal_cut.rs")),
    );
    script.insert_str(script.find(anchor).unwrap(), &helper);
    Ok(script)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join(SOURCE);
    let script = compose(&path)?;
    fs::write(path, script)?;
    Ok(())
}

#[test]
#[ignore = "requires the pinned checkout and Python 3.14"]
fn compose_metal_builder() -> Result<()> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine")
        .join(SOURCE);
    let dir = tempfile::tempdir()?;
    let entry = dir.path().join("pso_offline.py");
    fs::write(&entry, compose(&path)?)?;
    crate::run(
        std::process::Command::new("python3.14")
            .args(["-I", "-m", "py_compile"])
            .arg(entry),
    )
}
