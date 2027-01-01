//! Reuse the shared ray-tracing validator, keeping the caller's byte-slice
//! type and the existing variation map for paired graphics stages.
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    crate::shader_split::section(
        script,
        "def sead_prim_nvn1(d, label):",
        "BAHS_VAR = {}",
        r#"def sead_prim_nvn1(d, label):
    return _network_shaders(d, label, 'nvn1')

def _network_shaders(d, label, op, **fields):
    (rows,pairs), _ = _scan_data('networks', d, op=op, **fields)
    out = []
    for suffix, st, c, nc, k, nk in rows:
        ctl, code = d[c:c+nc], d[k:k+nk]
        if st != 'rt' or not check(label, st, ctl, code):
            out.append((label+suffix, st, ctl, code))
    BAHS_VAR.update((label+name, label+variation) for name, variation in pairs)
    return out

def sead_prim_shaders(d, label):
    return _network_shaders(d, label, 'primitive')

def ndsr_shaders(d, label):
    return _network_shaders(d, label, 'pack')

def ndve_shaders(d, label):
    return _network_shaders(d, label, 'ndve')

def roul_shaders(d, label):
    return _network_shaders(d, label, 'roul')

def roulibr_networks(d, start, label, tag):
    return _network_shaders(d, label, 'loose', start=start, tag=tag)

def roulibr_table(d):
    return _scan_data('networks', d, op='table')[0]

"#,
    )
}
