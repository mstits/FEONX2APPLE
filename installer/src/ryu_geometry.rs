//! Keep SPIRV-Cross invocation and file ownership with the build worker.
//! The in-process Rust library decides whether to replace each module.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def gs_slice(spv):")
        .context("Missing geometry classifier")?;
    let end = script
        .find("def geometry_finish(key, w, j, c1):")
        .context("Missing geometry pipeline")?;
    ensure!(
        start < end
            && script[start..end].contains("def spv_single_lane(path):")
            && script[start..end].contains("def _ep_drop(x, ids):"),
        "Missing subgroup rewrite"
    );
    script.replace_range(start..end,r#"def gs_slice(spv):
    result = dmsh_pch.spawn_run([SPIRV_CROSS, spv, '--version', '450'], capture_output=True, text=True)
    return None if result.returncode else _feo_shader.gs_slice(result.stdout)


def spv_single_lane(path):
    with open(path, 'rb') as f: rewritten = _feo_shader.single_lane(f.read())
    if rewritten is None: return False
    with open(path, 'wb') as f: f.write(rewritten)
    return True


"#);
    Ok(())
}
