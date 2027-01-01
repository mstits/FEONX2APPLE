//! Retain the pinned Metal helper and public Python entry points. The
//! installed worker sends each candidate shader across the bridge once.
use anyhow::{Context, Result};

const BOUNDED: &str = r#"def bounded_uniform_reads(msl):
    if '_c%d)._m0[' % abi.CBSIZE_BANK not in msl or 'select(' not in msl: return msl, {}
    result = _feo_shader('guards', 'bounded_uniform_reads', msl=msl, bank=abi.CBSIZE_BANK)
    if result is None: return msl, {}
    return result[0], {int(k): v for k, v in result[1].items()}

"#;

const HMMA: &str = r#"def hmma_bslots(msl, open_at, end, fcalls, writers):
    calls = [(m.start() - open_at, args) for m, args in fcalls]
    modes = _feo_shader('guards', 'hmma_bslots', msl=msl[open_at:end], calls=calls, writers=list(writers))
    if modes is False: raise IndexError('list index out of range')
    return {open_at + calls[i][0]: mode for i, mode in modes}

def hmma_msl(msl):
    if 'dmsh_hmma16816_f16(' not in msl: return msl
    result = _feo_shader('guards', 'hmma_msl', msl=msl, template=HMMA_BODY)
    if result is False: raise IndexError('list index out of range')
    return msl if result is None else result

"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "_CB_ROW_CMP =",
            "# Bounded storage-buffer length-table tests",
            BOUNDED,
        ),
        ("HMMA_COPY =", "def _feo_storage(", HMMA),
    ] {
        let from = script
            .find(start)
            .with_context(|| format!("Missing shader guard {start}"))?;
        let to = from
            + script[from..]
                .find(end)
                .with_context(|| format!("Missing shader guard boundary {end}"))?;
        script.replace_range(from..to, replacement);
    }
    Ok(())
}
