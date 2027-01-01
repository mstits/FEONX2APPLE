//! Exercise the installed worker with a real synthetic SQLite cache and library
//! images. No shader compiler or application is launched.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, collections, contextlib, errno, hashlib, io, json, os, re, shutil, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

root = Path(sys.argv[1])
tools = root / 'dm/gfx/tools'
sys.path[:0] = [str(tools), str(root / 'dm/tools')]
import shader_cache, shader_lib, romfs, dmsh_abi as abi
installed = sys.argv[2] == 'installed'
if installed:
    bridge = abi._feo_shader
    calls = collections.Counter()
    def _feo_shader(stage, action, **fields):
        assert stage == ('cache_stage' if action in ('stage', 'failure') else 'compiler')
        calls[action] += 1
        return bridge(stage, action, **fields)

source = (tools / 'dmsh_build.py').read_text()
ast.parse(source)
def block(start, end):
    first = source.index(start)
    return compile(source[first:source.index(end, first)], 'dmsh_build.py', 'exec')
exec(block('def label_dir(', 'def cache_outputs('))
exec(block('OUT_KEY = re.compile(', 'STAMP_BEFORE ='))
exec(block('def owned_output(', 'OLD_IMAGE = {}'))
dmsh_chain = SimpleNamespace(STAMP='inputs.tsv')
dmsh_rt_compile = SimpleNamespace(is_rt_key=lambda k: bool(re.fullmatch(r'rt_library(?:_[0-9a-f]{10})?',k)))
STORE = shader_cache.Store('compiler.db')
put, ids, restore, write = STORE.put_file, STORE.blob_ids, STORE.to_file, shader_lib.write
def signature(data): return hashlib.sha256(data).hexdigest()

def publish(i, mode):
    global out, IOSOUT, STAGE_DIR, STAGE, OLD_IMAGE, INPUTS, STAMP_BEFORE, STAGE_RESETS
    global RT_KEYS, BUILD_RT, want, _owned_rt
    STAGE = f'stage/{i}_{mode}'
    base = Path('outputs λ')
    out, IOSOUT = str(base/'mac'), str(base/'ios') if i%2 else ''
    label = 'ios' if IOSOUT and i%3 else 'mac'
    STAGE_DIR = {t:str(base/('work-'+t)) for t in ('mac','ios') if label_dir(t) and i%4}
    d, sd = Path(label_dir(label)), Path(stage_dir(label))
    image = shader_lib.image_of(str(d))
    target = f'{STAGE}/{label}/'
    a,b,c = (f'{3*i+j:016x}' for j in range(3))
    partial = bool(i%3)
    want = {a} if partial else set()
    RT_KEYS = {c} if i%7 else set()
    BUILD_RT = i%11 == 1
    INPUTS = f'input{i}'
    STAMP_BEFORE = {label: [None, 'old', INPUTS][(i//3)%3]}
    _owned_rt = {label: BUILD_RT or not RT_KEYS or STAMP_BEFORE[label] != INPUTS}
    OLD_IMAGE = {}
    base.mkdir()
    if partial:
        prior = {a+'_bf.metallib':b'stale', b+'_b.json':b'kept', c+'_b.json':b'kept',
            'inputs.tsv': b'original', 'rt_library_b_index.json':b'index',
            'rt_library_00abcde123_b.json': b'rt', 'rt_library_b.metallib':b'compiled',
            'rt_library_Z_b.json':b'other', a+'_m3.metallib':b'mesh', 'side λ':b'old'}
        write(prior, image,share={b+'_b.json':'shared', c+'_b.json':'shared'})
        OLD_IMAGE[label] = romfs.Path(image)
    for t in ('mac', 'ios'):
        if not label_dir(t): continue
        folder = Path(stage_dir(t))
        folder.mkdir(parents=True)
        for n in ('_b.metal','_b.json','_b.metallib','_bl3.metallib','_b.tmp-1','_b.json.tmp'):
            data = b'metal' if n.endswith('.metallib') else (t+n).encode()+bytes([i])
            (folder/(a+n)).write_bytes(data)
        (folder/'side λ').write_bytes(b'stage')
        (folder/'.hidden').write_bytes(b'ignore')
        (folder/(a+'_directory')).mkdir()
    STORE.full = mode == 'empty'
    STAGE_RESETS = STORE.resets
    writes, reads, progress = [], [], []
    def put_file(key, path):
        writes.append(key)
        put(key, path)
        if mode == 'reset' and i%4 == 0: STORE.resets += 1
    with patch.object(STORE,'put_file',put_file):
        commit(a)
        commit(names=['side λ','.hidden','absent',a+'_b.json.tmp'])
    if mode == 'rollback': STORE.full = bool(i%2)
    if i%5:
        d.mkdir(exist_ok=True)
        (d/(a+'_b.metal')).write_bytes(b'destination')
        (d/'disk-only').write_bytes(b'local')
    if i%7:
        (sd/(a+'_b.metal')).write_bytes(b'scratch')
        (sd/'loose λ').write_bytes(b'new')
    if not want: (sd/'inputs.tsv').write_bytes(b'fresh')
    before = [output(label, n) for n in (a+'_b.metal',a+'_bf.metallib',b+'_b.json','side λ')]
    def blob_ids(prefix):
        if mode == 'reset' and i%4 == 1: STORE.resets += 1
        return ids(prefix)
    def to_file(key, path):
        reads.append(key)
        if mode == 'fallback' and i%5 == 1 and len(reads) == 1:
            (d/(a+'_bl3.metallib')).write_bytes(b'appeared during restore')
        if mode == 'rollback' and len(reads) == 2:
            STORE.full = True
            raise OSError(errno.ENOSPC if i%2 else errno.EIO, 'restore failure')
        if mode == 'fallback' and i%9 == 0 and len(reads) == 1: return False
        return restore(key,path)
    def writer(*args, **kw):
        if mode in ('fallback','empty','rollback'):
            if mode == 'fallback' and i%5 == 0:
                err = ValueError('bad image')
                err.errno = errno.ENOSPC
                raise err
            raise OSError(errno.EIO if mode == 'rollback' or i%2 else errno.ENOSPC,'image failure')
        write(*args, **kw)
        if mode == 'reset' and i%4 >= 2:
            STORE.resets += 1
            if i%4 == 3: raise OSError('lost cache')
    stdout, stopped = io.StringIO(), None
    with patch.object(STORE,'blob_ids',blob_ids), patch.object(STORE,'to_file',to_file), \
         patch.object(shader_lib,'write',writer), contextlib.redirect_stdout(stdout):
        try: publish_library(label,(lambda *args:progress.append(args)) if i%3 else None)
        except SystemExit as err: stopped = str(err)
    STORE.full = False
    staged = [(k, signature(STORE.get(k))) for k in sorted(STORE.names(STAGE+'/'))]
    STORE.delete_prefix(STAGE+'/')
    files = [(str(p),signature(p.read_bytes())) for p in sorted(base.rglob('*')) if p.is_file()]
    shutil.rmtree(base)
    return [writes, reads, progress, stopped, stdout.getvalue(), staged, files, [None if b is None else b.hex() for b in before]]

report = block("SLOTK = {abi.KIND_CBUF" if installed else "st = collections.Counter(r[1] for r in res)",
               'shader_regressions.report_losses(ok)')
def diagnostics(i):
    global res, PRE_STATS, BF_STATS, VIN_STATS, SIDE_STATS, PULL_STATS, BC_STATS
    global MESH_STATS, PV_STATS, PVM_STATS, MTL
    def counters(seed, keys):
        return collections.Counter({key:(seed+3*j)%23 for j,key in enumerate(keys) if (seed+j)%4})
    PRE_STATS = counters(i, ['hit','miss','new key','rule changed','code fingerprint changed: all rebuilt'])
    kinds = ['generated','failed','not generated','inputs','float only','no stage input','unit','unit failed']
    BF_STATS, VIN_STATS, SIDE_STATS, PULL_STATS, BC_STATS = [counters(i+j,kinds) for j in range(5)]
    PV_STATS = counters(i,kinds) if i%2 else collections.Counter()
    MESH_STATS = counters(i,['variation pairs','built','not composed'][:i%4])
    PVM_STATS = counters(i,['not generated','failed','built'][:(i//3)%4])
    MTL = SimpleNamespace(summary=lambda:f'metal summary {i}')
    res = []
    count = [0,1,1023,1024,1025,2049][i] if i < 6 else 1 + (i*37)%97
    for j in range(count):
        k = f'{i*4096+j:016x}'
        if (j+i)%5 == 0 or i%13 == 1:
            res.append((k,['MSL failed','RT failed','no input'][j%3],f'error {j%19}',None))
            continue
        bindings = []
        for z in range((i+j)%7):
            b = dict(kind=[abi.KIND_UNKNOWN,abi.KIND_TEX,abi.KIND_C1,abi.KIND_SAMP,abi.KIND_AS][(z+j)%5],
                     msl_name=f'field{j%23}'+'Ω'*30+str(i),fetch1d=(z+j)%3,fetch1d_size=z%2)
            if z%3: b['reg'] = 0 if z%2 else None
            bindings.append(b)
        notes = [f'query {j%13} ({z})' for z in range((i+j)%4)]
        notes += [f'translator: note {j%17} (λ)']*((i+2*j)%5)
        r = dict(dm_ctl=k,drv_reads={bank: {} for bank in ['0','2','1'][:(i+j)%4]},
                 drv_unfillable=[f'c0+{n+j%31}' for n in range((i+j)%3)],bindings=bindings,notes=notes)
        res.append((k,'ok','',r))
    output = io.StringIO()
    with contextlib.redirect_stdout(output): exec(report,globals())
    assert ok == [r[3] for r in res if r[1] == 'ok']
    return output.getvalue()

for i in range(256):
    results = [publish(i,mode) for mode in ('normal','fallback','rollback','empty','reset')]
    results.append(diagnostics(i))
    print(json.dumps(results, separators=(',',':')))
STORE.close()
if installed:
    assert min(calls[k] for k in ('stage','overlay','restore','failure','count','report')) >= 256, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let output = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} shader compiler probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_compiler() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 256 && actual.lines().count() == 256,
        "Incomplete shader compiler comparison"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        ensure!(a == b, "Shader compiler mismatch in round {i}");
    }
    Ok(())
}
