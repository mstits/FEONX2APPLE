//! Exercise the installed shader cache paths with the real SQLite store,
//! synthetic records and reflection. No translation or compiler is needed.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, collections, hashlib, json, os, re, sys, threading
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

root = Path(sys.argv[1])
tools = root / 'dm/gfx/tools'
sys.path[:0] = [str(tools), str(root / 'dm/tools')]
import shader_cache
installed = sys.argv[2] == 'installed'
if installed:
    import dmsh_mtlcache
    from dmsh_abi import _feo_shader as bridge
    calls = collections.Counter()
    def _feo_shader(stage, action, **fields):
        assert stage == ('cache_stage' if action == 'outputs' else 'cache')
        calls[action] += 1
        return bridge(stage, action, **fields)
    _feo_shader.cache_key = bridge.cache_key
    _feo_shader.cache_chain = bridge.cache_chain
    _feo_shader.mtlcache = bridge.mtlcache

source = (tools / 'dmsh_build.py').read_text()
ast.parse(source)
def block(start, end):
    pos = source.index(start)
    return compile(source[pos:source.index(end, pos)], 'dmsh_build.py', 'exec')
exec(block('def shader_key(', 'CAS_USED ='))
exec(block('def cache_outputs(', 'def write_refl('))
plan = block('for key in keys: digests[key]', "    progress('cache check'")
dmsh_facts = SimpleNamespace(row=lambda k, v: f'{k}\t{v}\n')
dmsh_rt_compile = SimpleNamespace(is_rt_key=lambda k: k.startswith('rt_library'))
def stage_dir(label):
    return folders.get(label, '')
def shader_rule_source(name):
    return b'\0rule' + name.encode() if seed % 5 else b''
def rec_of(k):
    return loc[k][0], records[k]
def output(label, name):
    assert label == 'mac'
    return None if name.startswith('absent') else b'pixel'
def signature(items):
    return [(key, hashlib.sha256(data).hexdigest()) for key, data in sorted(items)]
def files():
    return signature((str(p), p.read_bytes()) for d in folders.values() for p in Path(d).iterdir())
def clear():
    for d in folders.values():
        for p in Path(d).iterdir(): p.unlink()

STORE = shader_cache.Store(Path('cache.db').resolve())
CAS_LOCKS, CAS_LOCKS_GUARD = {}, threading.Lock()
CHAIN = '0123aabbccdd'
for seed in range(240):
    PRE_STATS = collections.Counter()
    TARGETS = ({'mac'}, {'ios'}, {'mac','ios'})[seed % 3]
    folders = {'mac': 'mac space λ'}
    if 'ios' in TARGETS: folders['ios'] = 'ios'
    for d in folders.values(): Path(d).mkdir(exist_ok=True)
    vertex, pixel, other = [f'{seed * 3 + n:016x}' for n in range(3)]
    keys = [vertex, pixel]
    loc = {k:(f'pack {seed+i}',) for i, k in enumerate([vertex, pixel, other])}
    records = {k:bytes([seed, 0, 255, i]) * (0, 1, 15, 16, 17, 1025)[(seed+i)%6]
               for i,k in enumerate(loc)}
    FACTS = {vertex:'élève'} if seed & 1 else {}
    MAP_ROWS = {vertex: b'row\x00\x80'} if seed & 2 else {}
    MAP_CONFLICT_ROWS = {vertex:b'conflict\n'} if seed & 4 else {}
    PROFILE_ROWS = f'flag={seed}'.encode()
    CODE_FP, TOOL_FP = f'code {seed}', b'tool\0' + bytes([seed])
    PAIRS = {vertex: {other, pixel}} if seed % 4 else {}
    if seed % 11 == 1: PAIRS[vertex] = {pixel, 'absent'}
    if seed % 13 == 2: PAIRS[pixel] = {vertex}
    SOURCE_ONLY = seed % 17 == 0
    digests, rule_fps, cache_reasons, cache_hits = {}, {}, {}, set()
    exec(plan)
    before = [dict(digests), dict(rule_fps), dict(cache_reasons)]
    key = vertex
    if seed % 7 == 0:
        key = 'rt_library' if seed % 2 else f'rt_library_{seed:010x}'
        digests[key], rule_fps[key] = hashlib.sha256(key.encode()).hexdigest(), 'rt'
    digest, rule = digests[key], rule_fps[key]
    prefix = cache_path(digest) + '/'
    index = cache_meta_path(key)
    STORE.delete_prefix(prefix)
    STORE.delete_prefix(index)
    old = ({}, {'rule_fp':'x'}, {'code_fp':CODE_FP,'rule_fp':'other'},
           {'code_fp':CODE_FP,'rule_fp':rule})[seed % 4]
    if seed % 5: STORE.put(index, json.dumps(old).encode())
    miss = cache_lookup(key, digest, rule, CODE_FP)
    reflection = dict(chain='stale', stage='ps', note='λ', value=1.5, nested={'chain':'unchanged'})
    for side in ('fetch','vin','pull','bias_depth','alpha','logic','entry_u_side',
                 'chain_metal_cut','per_vertex','per_vertex_lib','pvm'):
        reflection[side] = seed
    for label, directory in folders.items():
        for i, suffix in enumerate(('_b','_bg0','_bg1','_bg2','_bg3','_bg4','_bgv','_bl0','_bl1','_bl3','_bx')):
            if i and (seed + i) % 4: continue
            for j, ext in enumerate(('.json','.metal','.metallib')):
                if i == 0 and seed % 19 == 1 and j == (seed//19)%3: continue
                p = Path(directory) / (key + suffix + ext)
                p.write_bytes(json.dumps(reflection).encode() if j == 0 else bytes([seed,0,i,j]))
    disk = cache_outputs(key, digest)
    # Abort just before the index write. A partial publication must roll back.
    if disk and seed % 8 == 0:
        put = STORE.put
        def interrupt(name, data, *a):
            if name == index: raise InterruptedError()
            put(name, data, *a)
        with patch.object(STORE, 'put', interrupt):
            try: publish_cache(key, digest, rule, CODE_FP)
            except InterruptedError: pass
        assert not STORE.names(prefix)
    publish_cache(key, digest, rule, CODE_FP)
    clear()
    STORE.put(prefix+'mac/'+key+'_bg99.json', b'unexpected')
    stored = signature((n, STORE.get(n)) for n in STORE.names(prefix)|STORE.names(index))
    lookup = cache_lookup(key, digest, rule, CODE_FP)
    cached = cache_outputs(key, digest, cached=True)
    # A pruned entry is still named until the worker attempts to read it.
    if cached and seed % 5 == 0:
        get = STORE.get
        missing = prefix+'mac/'+cached[1]['mac'][seed % len(cached[1]['mac'])]
        with patch.object(STORE, 'get', lambda name: None if name == missing else get(name)):
            assert not restore_cache(key, digest)
        clear()
    restored = restore_cache(key, digest)
    after = files()
    clear()
    digests, rule_fps, cache_reasons, cache_hits = {}, {}, {}, set()
    exec(plan)
    print(json.dumps([before, miss, disk, stored, lookup, cached, restored, after,
         PRE_STATS, cache_reasons, sorted(cache_hits)], sort_keys=True, separators=(',', ':')))
STORE.close()
if installed:
    assert min(calls[k] for k in ('pair','outputs','miss')) > 200, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} shader cache failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned and installed shader tools"]
fn shader_cache_artifacts() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
        (".feo-shader-mtlcache", "dm/gfx/tools/dmsh_mtlcache.py"),
    ])?;
    let reference = run(&h, "reference")?;
    let installed = run(&h, "installed")?;
    ensure!(
        reference.lines().count() == 240 && installed.lines().count() == 240,
        "Incomplete cache trials"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(a == b, "Shader cache mismatch in case {i}");
    }
    Ok(())
}
