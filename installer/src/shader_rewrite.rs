//! Install only the early passes. Keep the pinned Metal snippets, ABI and
//! scanner objects that the upstream scanner conformance tests exercise.
use anyhow::{Context, Result};

fn replace(script: &mut String, start: &str, end: &str, text: &str) -> Result<()> {
    let at = script
        .find(start)
        .with_context(|| format!("Missing shader rewrite {start}"))?;
    let to = at
        + script[at..]
            .find(end)
            .with_context(|| format!("Missing rewrite boundary {end}"))?;
    script.replace_range(at..to, text);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    replace(
        script,
        "def precise(",
        "PER_VERTEX_BASE =",
        r#"def _feo_rewrite(action, msl, **fields):
    out = _feo_shader('rewrite', action, msl=msl, **fields)
    return msl if out is None else out

def precise(msl):
    return _feo_rewrite('precise', msl) if 'fast::' in msl else msl

"#,
    )?;
    replace(script, "PER_VERTEX_IN =", "METAL4 =", "")?;
    replace(
        script,
        "def per_vertex_locs(",
        "BIT0_BODY =",
        r#"def per_vertex_locs(msl):
    if 'dm_pv' not in msl: return []
    return _feo_shader('rewrite', 'per_vertex_locs', msl=msl, base=PER_VERTEX_BASE)

def per_vertex(msl):
    if 'dm_pv' not in msl: return msl
    return _feo_rewrite('per_vertex', msl, base=PER_VERTEX_BASE)

def per_vertex_prim(msl):
    if METAL4 not in msl: return None, []
    return tuple(_feo_shader('rewrite', 'per_vertex_prim', msl=msl, base=PER_VERTEX_BASE))

def bit0_operand(e):
    return _feo_shader('rewrite', 'bit0_operand', msl=e)

"#,
    )?;
    replace(
        script,
        "def bit0_mask(",
        "# On Apple's AGX1",
        r#"def bit0_mask(msl):
    if ' ? (-1) : 0;' not in msl: return msl
    return _feo_rewrite('bit0_mask', msl)

"#,
    )?;
    replace(
        script,
        "def tg_fence(",
        "# LDSM's brackets.",
        r#"def tg_fence(src):
    if 'dmsh_tg_fence' not in src: return src
    return _feo_rewrite('tg_fence', src, helper=TG_FENCE)

"#,
    )?;
    replace(
        script,
        "def ldsm_barriers(",
        "# Workaround for Apple's AGX3",
        r#"def ldsm_barriers(src):
    if LDSM_BARRIER not in src: return src
    return _feo_rewrite('ldsm_barriers', src, helper=LDSM_BARRIER_DEVICE)

"#,
    )?;
    replace(
        script,
        "def float_add_msl(",
        "_GSIZE =",
        r#"def float_add_msl(msl):
    if 'atomic_compare_exchange_weak_explicit' not in msl: return msl
    return _feo_rewrite('float_add_msl', msl, helper=FLOAT_ADD_HELPER)

def mul_extended(msl):
    if 'spvMulExtended' not in msl: return msl
    return _feo_rewrite('mul_extended', msl)

"#,
    )?;
    replace(
        script,
        "def select_guards(",
        "# Statically-bounded computed",
        r#"def select_guards(msl):
    if 'spvDescriptorSet0' not in msl or ' ?' not in msl: return msl
    return _feo_rewrite('select_guards', msl, cb=str(abi.CBSIZE_BANK), sb=str(abi.SBLEN_BANK))

"#,
    )?;
    replace(
        script,
        "_CB_ROW_SEL =",
        "# Bounded storage-buffer length-table",
        r#"
def bounded_uniform_reads(msl):
    marker = '_c%d)._m0[' % abi.CBSIZE_BANK
    if marker not in msl or 'select(' not in msl: return msl, {}
    facts = []
    for body in BIT0_BODY.finditer(msl):
        facts.append({})
        if marker not in body[0] or 'select(' not in body[0]: continue
        matches = _CB_ROW_CMP.findall(body[0])
        if not matches: continue
        defs = c1_guard.Definitions(body[0])
        iv = c1_guard.Interval(defs)
        for name, idx, stage, row, comp in matches:
            if name in defs:
                facts[-1][name] = (idx, stage, int(row), comp, *iv.expression(idx))
    if not any(facts): return msl, {}
    result = _feo_shader('rewrite', 'bounded_uniform_reads', msl=msl, facts=facts)
    if result is None: return msl, {}
    return result[0], {int(k): v for k, v in result[1].items()}

"#,
    )?;
    replace(
        script,
        "_STABLE_ANY =",
        "# A game uniform word tested",
        r#"
def sb_fits(msl):
    if '_c%d' % abi.SBLEN_BANK not in msl or 'dm_sb_fits_mask' in msl: return msl
    return _feo_rewrite('sb_fits', msl, sb=str(abi.SBLEN_BANK), helper=SB_FITS_FC)

"#,
    )?;
    replace(script, "_UTEST_LEFT =", "UWORD = (", "")?;
    replace(
        script,
        "def uniform_tests(",
        "# Ampere HMMA.16816",
        r#"def uniform_tests(msl):
    if 'spvDescriptorSet0' not in msl or 'as_type<' not in msl: return msl
    return _feo_rewrite('uniform_tests', msl, helper=UWORD)

"#,
    )
}
