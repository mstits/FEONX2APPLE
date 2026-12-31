//! Keep the existing Python entry points for the shader build and mesh tools.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = "# Shared memory byte and half-word stores (";
    let stop = "# Border colours: Maxwell's sampler";
    ensure!(
        script.matches(start).count() == 1 && script.matches(stop).count() == 1,
        "Unexpected shader storage boundaries"
    );
    let begin = script.find(start).context("Missing shared store pass")?;
    let end = begin + script[begin..].find(stop).context("Missing border pass")?;
    script.replace_range(begin..end, r#"def _feo_storage(action, msl, **fields):
    result = _feo_shader('storage', action, source=msl, **fields)
    return msl if result is None else result

def shared_store_msl(msl):
    if 'dmsh_shared_store' not in msl: return msl
    return _feo_storage('shared_store_msl', msl)

def storage_subword_msl(msl):
    if 'dmsh_sparse_storage_load' not in msl or 'insert_bits' not in msl: return msl
    return _feo_storage('storage_subword_msl', msl)

def max_threads(msl, local):
    if not local or 'kernel void main0(' not in msl: return msl
    return _feo_storage('max_threads', msl, local=local)

def tg_spill(msl):
    if 'threadgroup ' not in msl: return msl, 0
    result = _feo_shader('storage', 'tg_spill', source=msl, limit=abi.TG_MAX, slot=abi.TG_SLOT)
    return (msl, 0) if result is None else tuple(result)

def gather_quad(off):
    quad = _feo_shader('storage', 'gather_quad', offsets=list(off))
    return tuple(quad) if quad else None

GMEM_WIDE_FC = (
    f'constant bool dm_gmem_wide [[function_constant({abi.GMEM_WIDE_FC})]];\n'
    'constant bool dm_gmem_wide_live = is_function_constant_defined(dm_gmem_wide) && dm_gmem_wide;\n'
)
def _gmem_wide_gate(msl):
    return _feo_storage('_gmem_wide_gate', msl, declarations=GMEM_WIDE_FC)

def raw_noinline(msl, stage='cs'):
    if 'dmsh_raw_find' not in msl: return msl
    return _feo_storage('raw_noinline', msl, declarations=GMEM_WIDE_FC)

def raw_cache_by_value(msl):
    if 'dmsh_raw_find(' not in msl: return msl
    return _feo_storage('raw_cache_by_value', msl)

SPARSE_LIVE_FC = (f'constant bool dm_sparse_off [[function_constant({abi.SPARSE_OFF_FC})]];\n'
                  'constant bool dm_sparse_live = !is_function_constant_defined(dm_sparse_off) || !dm_sparse_off;\n')
def sparse_storage_inline(msl, stage='cs'):
    if 'dmsh_sparse_storage_' not in msl: return msl
    return _feo_storage('sparse_storage_inline', msl, mesh=stage == 'ms', declarations=SPARSE_LIVE_FC)

def _pure_shuffle_arg(expr):
    return _feo_shader('storage', '_pure_shuffle_arg', source=expr)

def const_subgroup_shuffle(msl):
    if 'spvSubgroup' not in msl: return msl
    return _feo_storage('const_subgroup_shuffle', msl)

def gather_offsets(msl):
    if 'spvGather' not in msl: return msl
    return _feo_storage('gather_offsets', msl)

"#);
    Ok(())
}
