//! Route the Apple7–9 mesh fallback through the shared Rust shader library.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("\nimport re\n")
        .context("Missing per-vertex mesh imports")?;
    ensure!(
        script[start..].contains("DRAW_SLOT = abi.PVM_DRAW_SLOT")
            && script[start..].contains("def variant(vs_src, pv_locs)"),
        "Unexpected per-vertex mesh ABI"
    );
    script.truncate(start);
    script.push_str(
        r#"
import dmsh_abi as abi, dmsh_pull, dmsh_rewrite

DRAW_SLOT = abi.PVM_DRAW_SLOT
PRIMS, MESH_BYTES, MESH_SCALARS, TG_BUDGET = _feo_shader('pvm', 'limits')


def _params(s):
    return _feo_shader('pvm', 'params', source=s)


def _pack_u4(expr, base, width):
    return _feo_shader('pvm', 'pack', expr=expr, base=base, width=width)


def _prims_for(vbytes, pbytes, nlocs, p_extra=0):
    return _feo_shader('pvm', 'prims', vertex=vbytes, primitive=pbytes, count=nlocs, extra=p_extra)


def select_locs(msl, game_locs, pair_locs=None):
    return _feo_shader('pvm', 'select', msl=msl, game=list(game_locs), pair=list(pair_locs or ()))


def variant(vs_src, pv_locs):
    parts, info = _feo_shader('pvm', 'variant', msl=vs_src, locs=list(pv_locs),
                               slot=DRAW_SLOT, base=dmsh_rewrite.PER_VERTEX_BASE)
    if parts is None: return None, info
    before, wide, src = parts
    if wide is not None: src = ''.join((before, dmsh_pull._HELPERS[wide], src))
    src = dmsh_rewrite.raw_cache_by_value(dmsh_rewrite.raw_noinline(src, 'ms'))
    return dmsh_rewrite.sparse_storage_inline(src, 'ms'), dict(info)
"#,
    );
    Ok(())
}
