//! Route active NVN layouts and NVN/NVN2 vertex capture entry generation to Rust.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("TF_SLOT = 8   # Metal vertex buffer")
        .context("Missing transform feedback slot")?;
    let end = start
        + script[start..]
            .find("RULES = []")
            .context("Missing shader rewrite rules")?;
    script.replace_range(start..end,r#"def tf_layout(key, ctl):
    # Avoid crossing the JSON boundary when no capture stream is active.
    if not any(struct.unpack_from('<4H', ctl, 0x6dc)): return None
    from dmsh_abi import _feo_shader
    try:
        layout = _feo_shader.feedback(bytes(ctl[:0x75b]))
    except ValueError as error:
        if str(error) == 'Missing feedback stream count': raise IndexError('index out of range') from None
        raise
    if isinstance(layout, str):
        print(f'[RED] {key}: {layout}', flush=True)
        return None
    return layout


def vs_tf(src, tf, geometry=False):
    from dmsh_abi import _feo_shader
    try:
        return _feo_shader.feedback(src.encode(),tf,geometry)
    except ValueError as error:
        if str(error).startswith('[RED] '): sys.exit(str(error))
        raise


"#);
    Ok(())
}
