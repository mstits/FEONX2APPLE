//! Replace the raster proofs of the pinned shader reflector. One call handles
//! a vertex or fragment, including every expression in its entry point.
//! Pass driver table ranges from the shared ABI to the Rust bounds checker.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def far_plane(body):")
        .context("Missing raster proofs")?;
    let len = script[start..]
        .find("def decode_tex(name):")
        .context("Missing reflection boundary")?;
    script.replace_range(start..start + len, r#"def far_plane(body):
    return _feo_shader('reflect', 'far', src=body)


def fullscreen_tri_info(src, c1=b''):
    return tuple(_feo_shader('reflect', 'triangle', src=src, c1=c1.hex() if c1 else ''))


def fullscreen_tri(src, c1=b''):
    return fullscreen_tri_info(src, c1)[0]


def _position(row):
    return dict(row) if row is not None else None


def pos_expr(src):
    return _position(_feo_shader('reflect', 'position', src=src))


def raster_facts(stage, src, c1=b''):
    if stage not in ('vs', 'ps'): return {}
    facts = dict(_feo_shader('reflect', stage, src=src, c1=c1.hex() if c1 and stage == 'vs' else ''))
    if stage == 'vs':
        if 'pos_expr' in facts: facts['pos_expr'] = _position(facts['pos_expr'])
        if 'uv_from_attr' in facts:
            facts['uv_from_attr'] = dict(facts['uv_from_attr'])
            facts['uv_affine'] = {key: dict(row) for key, row in facts['uv_affine']}
    return facts


"#);
    let start = script
        .find("INDEX_DEF = ")
        .context("Missing driver index analysis")?;
    let len = script[start..]
        .find("SAMPLE_ROWS = ")
        .context("Missing driver sample rows")?;
    script.replace_range(
        start..start + len,
        r#"
def index_range(src, expr):
    result = _feo_shader('reflect', 'index', src=src, expr=expr, samples=abi.C0_SAMPLE_BYTES)
    return None if result is None else tuple(result)


def drv_reads(src):
    rows = _feo_shader('reflect', 'driver', src=src, samples=abi.C0_SAMPLE_BYTES)
    return {bank: {'vec4_offsets': offsets, 'dynamic': dynamic} for bank, offsets, dynamic in rows}


"#,
    );
    let start = script
        .find("def unfillable(dr, stage):")
        .context("Missing driver table validation")?;
    script.replace_range(
        start..,
        r#"_EXTRA = {s: (SSBO[s], SSBO[s] + abi.C0_ROW * abi.C0_SSBO_SLOTS) for s in ('ts', 'ms')}
_EXTRA['cs'] = (abi.C0_CS_UBO, abi.C0_CS_UBO + abi.C0_ROW * abi.C0_CS_UBO_SLOTS)
_LAYOUT = dict(fill=DRV_FILL, samples=SAMPLE_ROWS, extra=_EXTRA)


def unfillable(dr, stage):
    return _feo_shader('reflect', 'unfillable', reads=list(dr.items()), shader_stage=stage, layout=_LAYOUT)
"#,
    );
    Ok(())
}
