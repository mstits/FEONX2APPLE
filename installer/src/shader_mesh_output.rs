// SPDX-License-Identifier: MIT
//! Keep target compiler callbacks and publication on the existing worker.
//! Rust produces the final source, reflection and ordered compilation plan.
use anyhow::{Context, Result};

const PAIR: &str = r#"def _mesh_product(action, vk, msl, **extra):
    return _feo_shader('mesh_output', action, vertex=vk, msl=msl, fetch=dmsh_pull.FETCH, wide=dmsh_pull.WL_MSL,
                       gmem=dmsh_rewrite.GMEM_WIDE_FC, sparse=dmsh_rewrite.SPARSE_LIVE_FC,
                       targets=list(TARGETS), ios=bool(IOSOUT), **extra)

def _mesh_compile(product, pair=None):
    path = os.path.join(w, product['path'])
    with open(path, 'w') as f: f.write(product.pop('source'))
    try:
        for label in product['targets']:
            MTL.compile(label, path, os.path.join(stage_dir(label), product['name']))
        if pair: MESH_STATS['built'] += 1
    except subprocess.CalledProcessError as e:
        if not pair: raise
        mesh_failed(pair, 'failed to compile', f'does not compile ({str(e)[:120]})')
    finally:
        try: os.unlink(path)
        except FileNotFoundError: pass
        if pair: commit(names=[product['name']])

def mesh_finish(pair):
    vk, gk = pair
    vs, gs, gj = (output('mac', n) for n in (vk + '_b.metal', gk + '_bl3.metal', gk + '_bl3.json'))
    if gs is None or gj is None: MESH_STATS['no lean geometry kernel'] += 1; return
    if vs is None: MESH_STATS['missing a library'] += 1; return
    try: vertex, kernel, reads = vs.decode(), gs.decode(), json.loads(gj)['geometry']['capture_reads']
    except ValueError as e: mesh_failed(pair, 'not composed', str(e)); return
    product = _mesh_product('pair', vk, vertex, geometry=gk, kernel=kernel, reads=reads)
    if 'error' in product: mesh_failed(pair, 'not composed', product['error'])
    else: _mesh_compile(product, pair)
"#;
const VERTEX: &str = r#"        product = _mesh_product('vertex', vk, raw.decode(), game=_game_pv_locs,
            pair=sorted({l for ps in PAIRS.get(vk, ()) for l in _ps_pv.get(ps, ())}),
            slot=dmsh_pvm.DRAW_SLOT, base=dmsh_rewrite.PER_VERTEX_BASE)
        if 'skip' in product: PVM_STATS[product['skip']] += 1; return
        try: _mesh_compile(product)
        except subprocess.CalledProcessError as e:
            PVM_STATS['failed'] += 1
            print(f'[RED] {vk}: pre-Apple10 per-vertex mesh library (<key>_bm) does not build ({str(e)[:120]})', flush=True)
            return
        name, pinfo = product['name'], dict(product['info'])
"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, code) in [
        (
            "def mesh_finish(pair):",
            "_mesh = sorted(dmsh_chain.mesh_pairs",
            PAIR,
        ),
        (
            "        vs_src = raw.decode()\n        pair_locs =",
            "        r['pvm'] = pinfo",
            VERTEX,
        ),
    ] {
        let a = script
            .find(start)
            .with_context(|| format!("Missing mesh output start {start}"))?;
        let b = a + script[a..]
            .find(end)
            .with_context(|| format!("Missing mesh output end {end}"))?;
        script.replace_range(a..b, code);
    }
    Ok(())
}
