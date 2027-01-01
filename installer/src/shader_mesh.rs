//! Keep the pinned command-line tool and Metal helper constants. Rust pulls
//! the vertex shader, reflects it and composes the mesh in one bridge call.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let (header, rest) = script
        .split_once("import re\nimport dmsh_geometry, dmsh_pull")
        .context("Missing passthrough mesh imports")?;
    let (abi, logic) = rest
        .split_once("\n_SCALAR = ")
        .context("Missing passthrough mesh layout")?;
    let (logic, cli) = logic
        .split_once("\nif __name__ == '__main__':")
        .context("Missing passthrough mesh driver")?;
    ensure!(
        abi.contains("PRIMS = 32 ")
            && abi.contains("MESH_BYTES = 32768 ")
            && abi.contains("DRAW_SLOT, GS_SLOT = 12, 13 ")
            && abi.contains("RUN_SLOTS = 31 ")
            && logic.contains("def compose(vs_src, gs_src, reads):"),
        "Unexpected passthrough mesh ABI"
    );
    *script = format!(
        r#"{header}import dmsh_pull{abi}


def out_bytes(src):
    return _feo_shader('mesh', 'out_bytes', msl=src)


def prims_for(vbytes):
    return _feo_shader('mesh', 'prims_for', vbytes=vbytes)


def _params(s):
    return _feo_shader('mesh', 'params', msl=s)


def guards(src):
    return _feo_shader('mesh', 'guards', msl=src)


def compose(vs_src, gs_src, reads):
    return _feo_shader('mesh', 'compose', msl=vs_src, kernel=gs_src, reads=reads,
                       fetch=dmsh_pull.FETCH, wide=dmsh_pull.WL_MSL)


if __name__ == '__main__':{cli}"#
    );
    Ok(())
}
