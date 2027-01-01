// SPDX-License-Identifier: MIT
//! Reuse the pinned Metal fragments and the runtime's own ABI values.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (begin, end, replacement) in [
        (
            "def border_emu(msl):",
            "# gl_FragCoord.z against a depth",
            r#"def border_emu(msl):
    if '.sample(spvDescriptorSet0.' not in msl: return msl
    out = _feo_shader('fragment', 'border_emu', msl=msl, samplers=abi.BORDER_SAMPLERS,
                      member=abi.BORDER_MEMBER, twin=abi.BORDER_TWIN, helpers=BORDER_LIVE_FC + BORDER_HELPERS)
    if out is False: raise IndexError('string index out of range')
    return msl if out is None else out

"#,
        ),
        (
            "def frag_z_snap(msl):",
            "# NVIDIA's float blender",
            r#"def frag_z_snap(msl):
    if 'gl_FragCoord.z' not in msl: return msl, 0
    out = _feo_shader('fragment', 'frag_z_snap', msl=msl, width=ZSNAP_WIDTH, helpers='\n' + ZSNAP)
    return (msl, 0) if out is None else tuple(out)


"#,
        ),
    ] {
        let start = script
            .find(begin)
            .with_context(|| format!("Missing shader pass {begin}"))?;
        let stop = start
            + script[start..]
                .find(end)
                .with_context(|| format!("Missing shader pass boundary {end}"))?;
        script.replace_range(start..stop, replacement);
    }
    Ok(())
}
