//! Keep the pinned MSL helper and public Python API. The Rust pass returns
//! rewritten source and the character offset at which to insert that helper.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "def split_params(",
            "BRACE = re.compile",
            r#"def split_params(text):
    return _feo_shader('loops', 'params', msl=text)

"#,
        ),
        (
            "def block_end(",
            "# Compute loop containment",
            r#"def block_end(src, start):
    if start < len(src) and src[start] not in '{}': return start
    return _feo_shader('loops', 'block_end', msl=src, start=max(0, start))

"#,
        ),
        (
            "_LOOP = re.compile",
            "    helper = f'''",
            r#"
def compute_loops(msl):
    if 'kernel' not in msl: return msl, []
    result = _feo_shader('loops', 'compute', msl=msl, slot=abi.LOOP_SLOT, poll=LOOP_ABORT_EVERY)
    if result is None: return msl, []
    if result == 'main0': raise KeyError(result)
    msl, head, sites = result
"#,
        ),
        (
            "    return msl[:head.end()] + helper + msl[head.end():], sites",
            "\n",
            "    return msl[:head] + helper + msl[head:], sites",
        ),
    ] {
        let from = script
            .find(start)
            .with_context(|| format!("Missing loop rewrite {start}"))?;
        let to = from
            + script[from..]
                .find(end)
                .with_context(|| format!("Missing loop rewrite boundary {end}"))?;
        script.replace_range(from..to, replacement);
    }
    Ok(())
}
