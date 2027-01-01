//! Run the pinned worker and its installed counterpart on the same synthetic
//! shaders. Compare tool order, retries, working files and ordered JSON. The
//! translator, backend rewrites and Metal compiler are deterministic doubles.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, collections, functools, hashlib, json, os, random, re, struct, subprocess, sys
from pathlib import Path
from types import SimpleNamespace as NS

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
installed = sys.argv[2] == 'installed'
if installed:
    from dmsh_abi import _feo_shader as bridge
    calls = collections.Counter()
    def _feo_shader(stage, action, **fields):
        assert stage in ('finish','compile_stages')
        calls[action] += 1
        return bridge(stage, action, **fields)
    def raw(action, src, **fields):
        assert action == 'finish'
        calls['reflect'] += 1
        return bridge.groups(action, src, **fields)
    _feo_shader.groups = raw

def load(file, names):
    tree = ast.parse((tools / file).read_text())
    funcs = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name in names]
    exec(compile(ast.Module(funcs, []), file, 'exec'), globals())

load('dmsh_build.py', {'finish','geometry_finish','_finish_plan','_finish_rewrite','write_refl'})
from dmsh_entry import layer_out
if not installed:
    load('dmsh_geometry.py', {'output_layout','passthrough'})
    load('dmsh_reflect.py', {'attributes'})

def digest(value):
    payload = json.dumps(value, ensure_ascii=False, separators=(',',':')).encode()
    return hashlib.sha256(payload).hexdigest()
def stage_dir(t): return t
def atomic_json(path, value):
    trace.append(['json',path,digest(value)])
    if path.endswith('geometry.json'): Path(path).write_text(json.dumps(value))
def clone(src, dst): trace.append(['clone',src,dst,digest(Path(src).read_text())])
def spv_single_lane(path): trace.append(['lane',path])
def gs_slice(path): return dict(loc=i%32,comp='xyzw'[i%4]) if i%9==0 else None
def ps_omap(data): return int.from_bytes(data[72:76],'little')
def partner_reads(key): return {1:3}
def vs_tf(src, table, geometry=False): return f' feedback-{len(table)}-{geometry}'
def vs_pad(key, src): return src+' padded', [3,i]
def cross_msl(path, msl):
    trace.append(['cross',path,msl])
    Path(msl).write_text(source)
    return NS(returncode=fail=='cross',stderr=' Spv error ')
def spawn_run(args, **kwargs):
    trace.append(['spawn',args,kwargs])
    if args[0]==XLATE:
        jobs = json.loads(Path(args[1]).read_text())
        trace.append(jobs)
        for j in jobs:
            Path(j['key']+'.res.json').write_text(json.dumps(res))
        return NS(returncode=fail=='xlate',stderr=' λ' * 150)
    reader = '.reader.' in args[-1]
    bad = fail=='reader' if reader else fail=='kernel'
    return NS(returncode=bad,stdout=source+(' reader' if reader else ' kernel'),stderr=' σ' * 150)

def compile_metal(target, file, lib):
    global attempts
    attempts += 1
    trace.append(['metal',target,file,lib,digest(Path(file).read_text())])
    if fail=='always' or (fail=='once' and attempts==1) or (fail=='ios' and target=='ios'):
        raise subprocess.CalledProcessError(3,'metal')
def vs_libraries(k, file, text):
    assert Path(file).read_text()==text
    compile_metal('vs',file,k)
    return {'pull':dict(slot=i,entry='v')}, {'mac'}
def ps_libraries(k, file, text, binds):
    assert Path(file).read_text()==text
    trace.append(binds)
    compile_metal('ps',file,k)
    return {'fetch':dict(count=i,slot=1)}

def rewrite(name, src, *args):
    trace.append([name,args])
    if fail==name or (fail=='reader-check' and ' reader' in src and name=='check_msl'):
        raise ValueError(name+' λ'*100)
    text = src+' '+name
    if name=='bounded_uniform_reads': return text, {2:i*16,3:14,8:20}
    if name=='tg_spill': return text, i*32 if i%3 else 0
    if name=='compute_loops': return text, [{'z':i,'a':True}] if i%2 else []
    if name=='apply': return (text if i%5 else src), i
    if name in ('frag_z_snap','discard_late','discard_outputs','discard_unify','blend_zero'):
        return text, i%3
    if name=='lean': return (text if i%7 else ''), [2,3,i]
    if name in ('hull','domain'): return text, dict(mode=i,local=[1,1,1]) if i%11 else {}
    if name=='vs_depth': return text, text+' depth'
    if name=='vs_viewport_mask': return (text if i%3 else src), src
    if name=='vs_layer_entry':
        return (text,dict(loc=i,comp='z')) if i%4 else (src,None)
    if name=='to_stage':
        if i&1: args[0]['prim']=1
        if i&2: args[0]['spill']=1
    return text
class Tools:
    def __getattr__(self,name): return functools.partial(rewrite,name)
def reflect(key, stage, src, resources):
    if fail=='reflect': raise ValueError('bad layout '*30)
    return [dict(stage=stage,hash=digest(src),resources=resources)]
dmsh_reflect = Tools()
dmsh_reflect.reflect = reflect
if not installed: dmsh_reflect.attributes = attributes
dmsh_reflect.drv_reads = lambda src:{'0':dict(dynamic=i%2,vec4_offsets=[i])}
dmsh_reflect.unfillable = lambda dr,stage:[stage,i]
dmsh_reflect.raster_facts = lambda stage,src,c1:dict(stage=stage,bytes=len(c1))
dmsh_reflect.fragment_stores = lambda src:i%7==0
dmsh_reflect.pool_early_variant = lambda src:(None,'read_only','standard')[i%3]
dmsh_geometry = Tools()
if not installed:
    dmsh_geometry.output_layout = output_layout
    dmsh_geometry.passthrough = passthrough
dmsh_entry = Tools()
dmsh_entry.layer_out = layer_out
dmsh_entry.int_inputs = lambda src:{'1':'uint','3':'uint'} if i%3 else {}
dmsh_entry.vs_writes = lambda src,binds:i%5==1
dmsh_entry.fs_uint = lambda src:' typed' if i%4 else None
dmsh_entry.typed_ops = lambda src:dict(alpha=i&1,logic=i&2,dual=i&4,depth=i&8)
dmsh_rewrite = dmsh_metalwa = dmsh_meshstage = dmsh_tess = dmsh_atomic = Tools()
dmsh_wide = Tools()
dmsh_wide.constant_reads = lambda src,slots,mode:rewrite('constant_reads',src,sorted(slots),mode)
dmsh_side = NS(shared_body=lambda src:src+' shared' if i%7 else None,
    entry=lambda src,entry:dict(start=0,attr='x' if i%11==0 else '',ret='float4'),
    calling=lambda e,name,*args:name+' early')
dmsh_chain = NS(storage_constant_mode=lambda:'fp')
dmsh_pch = NS(spawn_run=spawn_run)
abi = NS(GMEM_MAP_CB_SLOT=255)
MTL = NS(compile=compile_metal,with_compiler=lambda t,meta:dict(meta,compiler=t))
XLATE, SPIRV_CROSS, XC, CHAIN = 'xlate','cross',['--msl'],'0123456789ab'
errors = ['cross','xlate','check_msl','per_vertex','select_guards','float_add_msl','gather_offsets',
    'hmma_msl','shared_store_msl','pool_arrays','uniform_tests','sb_fits','tg_spill','compute_loops',
    'vs_viewport_mask','apply','reflect','hull','domain','to_stage','always','once','ios','once']
geometry_errors = ['xlate','kernel','reader','check_msl','reader-check','lean','apply','sb_fits','always','ios']
rng = random.Random(73)
key = 'ab0123456789cdef'
Path('mac').mkdir()
Path('ios').mkdir()
for shader in ('vs','ps','hs','ds','cs','ts','ms','gs'):
    for i in range(256):
        trace, attempts = [], 0
        loc, pc_of, PAIRS = {key:('test λ.bin',i)}, {key:str(i)}, {key:['other']} if i%2 else {}
        TARGETS = [{'mac'},{'ios'},{'mac','ios'}][i%3]
        IOSOUT = 'ios' if 'ios' in TARGETS else None
        stage = 'cs' if shader in ('ts','ms') else shader
        job = dict(key=key,stage=stage,attr={'1':'float'},code='test.bin',no_facts=bool(i&1))
        if i%5: job['local'] = [i,2,3]
        if shader in ('vs','gs') and i%4==2: job['tf'] = [None,{'stride':i},None,{'stride':0}]
        if shader=='ps' and i&4: job['early_killer']=True
        if shader in ('ms','ts'):
            mesh = job['mesh_stage'] = dict(kind=shader,threads=32+i,payload=i*16)
            if shader=='ms': mesh['task']=bool(i&8)
            if i%23==0: mesh['refused']='unsupported shape'
        code = bytearray(rng.randbytes(128))
        if shader=='gs':
            code[3],code[11],code[15] = i%2, (i%255)+1, (1,6,7)[i%3]
            struct.pack_into('<H',code,16,i+1)
            if i%19==0: code[11]=0
            if i%29==0: code=code[:12]
        Path('test.bin').write_bytes(code)
        kind = dict(vs='vertex',ps='fragment',ds='vertex').get(shader,'kernel')
        source = f'{kind} out_type fn_{i} (\n' if i%13 else 'no entry\n'
        source += 'struct main0_out\n{\n'
        if i&1: source+='uint layer [[render_target_array_index]];\n'
        source += '};\n' + ''.join(f' uint{1+n%4} in_{n} [[attribute({n+1})]];\n' for n in range(i%7))
        if i&1: source += ' dmsh_raw_find'
        if i&2: source += ' dmsh_sparse_storage_'
        res = dict(notes=['σ',str(i)],geometry_stride=i+2,textures=[i],images=[2],
            cbufs=[dict(slot=n,fixed=i*3) for n in range(i%6)],
            sbufs=[dict(binding=rng.randrange(4),flags=rng.randrange(4),cb_slot=rng.choice([0,2,3,255]))
                   for n in range(i%9)])
        if i%2: res['first_store'] = {'slot':i,'component':3}
        Path(key+'.res.json').write_text(json.dumps(res))
        Path(key+'.spv').touch()
        modes = geometry_errors if shader=='gs' else errors
        fail = modes[i%len(modes)] if i<64 else ('once' if i%17==0 else None)
        try: result = finish(key,'.',job,bytes(code[:i%32]))
        except ValueError as e:
            if fail != "reflect" or shader != "vs": raise
            result = ("vertex reflection exception", str(e), None)
        print(shader,i,result[0],digest([job,result,trace]))
if installed:
    for action in ('resources','pipeline','retry','geometry','reflect'):
        assert calls[action]>0, calls
    assert calls['geometry']>200 and calls['reflect']>1200, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} shader finish failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = String::from_utf8(output.stdout)?;
    ensure!(rows.lines().count() == 2048, "Incomplete {mode} comparison");
    Ok(rows)
}

#[test]
#[ignore = "requires setup and pinned shader tools"]
fn shader_finish() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
        (".feo-shader-entry", "dm/gfx/tools/dmsh_entry.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    for (reference, installed) in expected.lines().zip(actual.lines()) {
        ensure!(
            reference == installed,
            "Shader finish mismatch {reference} != {installed}"
        );
    }
    println!("2048 synthetic shader finish traces matched the pinned worker");
    Ok(())
}
