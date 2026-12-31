//! Keep the pinned Metal source fragments, including the host's record ABI.
//! All decisions about fields, slots and code transformations live in Rust.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let before = script
        .split_once("def output_layout(")
        .context("Missing geometry header")?
        .0;
    let prologue = script
        .split_once("    pro += (")
        .context("Missing geometry prologue")?
        .1
        .split_once("    # Missing attributes")
        .context("Unknown geometry prologue end")?
        .0
        .trim_end();
    let header = script
        .split_once("    return (f'\\nstruct dm_geometry_capture")
        .context("Missing geometry capture")?
        .1
        .split_once("            'vertex void main0_gs('")
        .context("Unknown geometry capture end")?
        .0;
    ensure!(
        script.contains("WORDS = 144")
            && script.contains("CAPTURE_SLOT = 13")
            && script.contains("MASK_WORD = 5"),
        "Geometry ABI changed"
    );
    let mut result = before.replace("import re\nimport struct", "import os");
    result.push_str("MASK_WORD = 5\n_PROLOGUE = (");
    result.push_str(prologue);
    result.push_str("\n_HEADER = (f'\\nstruct dm_geometry_capture");
    result.push_str(header);
    result.push_str(
        r#")


def output_layout(code, input_topology):
    values = _feo_shader('geometry', 'layout', header=list(code[:20]), topology=input_topology)
    return {k: values[k] for k in ('vertices', 'invocations', 'output', 'index_stride')}


def reader(src):
    if 'gl_ViewportMask' not in src: return src
    return _feo_shader('geometry', 'reader', src=src)


def capture(src):
    return _feo_shader('geometry', 'capture', src=src, header=_HEADER, prologue=_PROLOGUE)


def output_words(src):
    return dict(_feo_shader('geometry', 'words', src=src))


def flatten_sets(path):
    _feo_shader('geometry', 'flatten', path=os.fsdecode(path))


def topology_pointer(src):
    return _feo_shader('geometry', 'topology', src=src)


def capture_input(src):
    if 'vertex_output' not in src: return src
    return _feo_shader('geometry', 'input', src=src)


def passthrough(code):
    return _feo_shader('geometry', 'passthrough', header=list(code[:4]))


def lean(src, out_stride):
    return tuple(_feo_shader('geometry', 'lean', src=src, stride=out_stride))
"#,
    );
    *script = result;
    Ok(())
}
