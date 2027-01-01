//! Run the complete finishing pipeline on synthetic Metal. The external
//! translator and compiler are replaced, but the actual entry generators,
//! reflection, resource passes and library generators are all exercised.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, collections, contextlib, functools, hashlib, io, json, os, re, struct, subprocess, sys
from pathlib import Path
from types import SimpleNamespace as NS

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_abi as abi, dmsh_wide, dmsh_geometry, dmsh_metalwa, dmsh_entry, dmsh_atomic
import dmsh_rewrite, dmsh_reflect, dmsh_pull, dmsh_vin, dmsh_fetch, dmsh_side
installed = sys.argv[2] == 'installed'
if installed:
    bridge, calls = abi._feo_shader, collections.Counter()
    def _feo_shader(stage, action, **fields):
        if stage == 'compile_stages': calls[action] += 1
        return bridge(stage, action, **fields)
    _feo_shader.groups = bridge.groups
    _feo_shader.pixel = bridge.pixel

body = (tools/'dmsh_build.py').read_text()
exec(body[body.index('VIN_STATS ='):body.index('pc_of, loc, RT_KEYS =')])
names = {'finish','geometry_finish','_finish_plan','_finish_rewrite','write_refl','ps_omap'}
functions = [n for n in ast.parse(body).body if isinstance(n,ast.FunctionDef) and n.name in names]
exec(compile(ast.Module(functions, []), 'dmsh_build.py', 'exec'))

def digest(data):
    return hashlib.sha256(data).hexdigest()
def stage_dir(t): return t if t == 'mac' or IOSOUT else ''
def atomic_json(path, value):
    text = json.dumps(value, ensure_ascii=False, separators=(',', ':'))
    trace.append([path,digest(text.encode())])
    if path.endswith('_geometry.json'): Path(path).write_text(text)
def clone(src,dst): trace.append(['clone',dst,digest(Path(src).read_bytes())])
def spv_single_lane(path): trace.append(['lane',path])
def gs_slice(path):
    return {'loc':i%9,'comp':'xyzw'[i%4]} if i%29==0 else None
def cross_msl(path,msl):
    Path(msl).write_text(source)
    return NS(returncode=0)
def spawn_run(cmd,**kwargs):
    if cmd[0] == XLATE:
        for job in json.loads(Path(cmd[1]).read_text()):
            name = job['key']
            data = struct.pack('<5I',0x07230203,0x10000,0,1,0)
            for suffix in ('.spv','.reader.spv'): Path(name+suffix).write_bytes(data)
            Path(name+'.res.json').write_text(json.dumps(resources))
        return NS(returncode=0)
    return NS(returncode=0,stdout=reader if cmd[-1].endswith('.reader.spv') else source)
def metal(t, path, libs, split=None):
    groups = split(b'fixture') if split else []
    trace.append([t,path,libs,groups,digest(Path(path).read_bytes())])
    if (split and i%9==0) or (i%23==0 and t=='ios'):
        raise subprocess.CalledProcessError(1,'metal')
dmsh_side.cut = lambda lib,*groups:[sorted(g) for g in groups]
MTL = NS(compile=lambda t,path,lib:metal(t,path,[lib]),compile_split=metal,
         with_compiler=lambda t,meta:dict(meta,compiler=t))
dmsh_pch = NS(spawn_run=spawn_run)
dmsh_chain = NS(storage_constant_mode=lambda:'fp')
dmsh_tess = dmsh_meshstage = NS()
XLATE, SPIRV_CROSS, XC, CHAIN = 'xlate','cross',['-msl'],'deadbeef'
key, w, PAIRS = '0123456789abcdef','.',{}
for target in ('mac','ios'): Path(target).mkdir()
for i in range(256):
    loc, pc_of = {key:('shader λ',i)}, {key:str(i)}
    TARGETS = [{'mac'},{'mac','ios'},{'ios'},set()][i%4]
    IOSOUT, IOS_PULL = ('ios' if 'ios' in TARGETS else None), bool(i&4)
    BF_WANT = {key} if i&8 else set()
    code = bytearray(128)
    code[3], code[11], code[15] = i%2, 1+i%255, [1,6,7][i%3]
    struct.pack_into('<H',code,16,1+i)
    struct.pack_into('<I',code,72,173*i)
    Path('test.bin').write_bytes(code)
    Path(key+'.spv').touch()
    resources = dict(cbufs=[],sbufs=[],notes=[str(i)],geometry_stride=i+2,textures=[],images=[])
    if i&16: resources['sbufs'] = [dict(binding=1,flags=2,cb_slot=19)]
    Path(key+'.res.json').write_text(json.dumps(resources))
    prefix = f'// synthetic λ {i}\nusing namespace metal;\n'
    extra = '    uint layer [[render_target_array_index]];\n' if i&1 else ''
    reader = prefix + 'struct main0_out\n{\n    float4 gl_Position [[position]];\n' + extra + '};\n'
    reader += 'vertex main0_out main0(uint id [[vertex_id]])\n{\n    main0_out out = {};\n    return out;\n}\n'
    ty = ['float4','uint4','int4'][i%3]
    vs = prefix + f'struct main0_in\n{{\n    {ty} data [[attribute({i%14})]];\n}};\n'
    vs += reader[len(prefix):].replace('uint id','main0_in in [[stage_in]], uint id')
    vs = vs.replace('    return out;', '    out.gl_Position = float4(in.data);\n    return out;')
    ps = prefix + f'struct main0_out\n{{\n    {ty} color [[color({i%3})]];\n}};\n'
    if i%17 == 0: ps += '[[early_fragment_tests]] '
    ps += 'fragment main0_out main0(float4 pos [[position]])\n{\n    main0_out out = {};\n'
    if i&16: ps += '    if (pos.x < 0) discard_fragment();\n'
    ps += f'    out.color = {ty}(pos);\n    return out;\n}}\n'
    cs = prefix + 'kernel void main0(uint i [[thread_index_in_threadgroup]])\n{\n'
    if i&8: cs += '    threadgroup uint words[16];\n    words[i & 15u] = i;\n'
    cs += '    float x = fast::min(1.0f, 2.0f);\n}\n'
    gs = prefix + 'struct Table { texture_buffer<float> trb_data [[id(1)]]; };\n'
    gs += 'kernel void main0() { float x = trb_data.read(0).x; }\n'
    for stage, source in [('vs',vs),('ps',ps),('cs',cs),('gs',gs)]:
        trace = []
        job = dict(key=key,stage=stage,code='test.bin',attr={})
        if stage=='cs': job['local'] = [i+1,1,1]
        if stage=='ps' and i&8: job['early_killer'] = True
        with contextlib.redirect_stdout(io.StringIO()) as messages:
            result = finish(key,w,job,bytes(code[:i%32]))
        assert result[0] in ('ok','geometry failed','metal failed'), result[:2]
        if i%23: assert result[0]=='ok', result[:2]
        data = json.dumps([trace,result,job,messages.getvalue()],ensure_ascii=False,separators=(',',':'))
        print(stage,i,digest(data.encode()))
if installed:
    assert calls['vertex'] >= 256 and calls['pixel_jobs'] >= 256 and calls['geometry'] >= 240, calls
    assert calls['pipeline'] >= 3 and calls['resources'] == 768 and calls['slice'] > 0, calls
"#;

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_compile_stages() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let run = |mode: &str| -> Result<String> {
        let home = tempfile::tempdir()?;
        let result = harness.command(home.path(), TRIALS, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode} compile stages: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 1024 && installed.lines().count() == 1024,
        "Incomplete stage traces"
    );
    for (a, b) in reference.lines().zip(installed.lines()) {
        ensure!(a == b, "Shader compile stage mismatch {a} != {b}");
    }
    Ok(())
}
