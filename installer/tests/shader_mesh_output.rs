// SPDX-License-Identifier: MIT
//! Replay the final mesh and per-vertex build steps with real shader
//! transformations and a synthetic compiler. No guest or device is used.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, hashlib, json, os, subprocess, sys
from pathlib import Path
from types import SimpleNamespace

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0,str(tools))
import dmsh_mesh, dmsh_pvm, dmsh_pull, dmsh_rewrite, dmsh_abi
script = (tools/'dmsh_build.py').read_text()
part = script[script.index('MESH_STATS = collections.Counter()'):script.index('\n',script.index("progress('compiling per-vertex mesh libraries', _i,"))]
program = compile(part,'mesh products','exec')
installed = sys.argv[2] == 'installed'
calls = collections.Counter()

def bridge(stage,action,**fields):
    assert stage == 'mesh_output'
    calls[action] += 1
    return dmsh_abi._feo_shader(stage,action,**fields)

class Pool:
    def __init__(self,n): assert n == 1
    def __enter__(self): return self
    def __exit__(self,*exc): pass
    def submit(self,action,key):
        return SimpleNamespace(result=lambda: action(key))

def sources(i):
    header = '#include <metal_stdlib>\nusing namespace metal;\n'
    decl = 'struct spvDescriptorSetBuffer0 { uint c; };\n'
    binding = 'constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]]'
    src = header + decl + 'struct main0_out\n{\n'
    src += f'    float4 m_{i} [[user(locn{i%5})]];\n'
    src += '    float4 pos [[position, invariant]];\n    float size [[point_size]];\n};\n'
    src += 'struct main0_in\n{\n    float4 m_0 [[attribute(0)]];\n};\n'
    for name in ['main0','main0_z'][:1+i%2]:
        src += (f'\nvertex main0_out {name}(main0_in in [[stage_in]], {binding})\n'
                '{\n    main0_out out = {};\n    out.pos = in.m_0;\n'
                '    out.size = 1.0;\n    return out;\n}\n')
    kernel = (header+decl+'kernel void main0('+binding+', uint3 gid [[thread_position_in_grid]], '
              'uint lane [[thread_index_in_simdgroup]])\n{\n    uint j = gid.x * 3u;\n'
              '    uint v = spvDescriptorSet0.trb_data[j];\n'
              '    float value = (*spvDescriptorSet0.vertex_output)._m0[v];\n'
              '    (*spvDescriptorSet0.geometry_vb_output)._m0[j] = value;\n'
              '    (*spvDescriptorSet0.geometry_ib_output)._m0[j] = v;\n}\n')
    if i%17==0: src = src.replace('main0_out','foreign_out')
    if i%19==0: kernel = kernel.replace('trb_data[j]', 'trb_data[0]')
    return src,kernel

def trial(i):
    trace=[]
    vk,gk,pk = [f'{3*i+n:016x}' for n in range(3)]
    vs,gs=sources(i)
    params = {vk+'_b.metal': vs.encode(), gk+'_bl3.metal': gs.encode(),
              gk+'_bl3.json':json.dumps({'geometry':{'capture_reads':[] if i%13==0 else [2]}}).encode(),
              vk+'_b.json':b'{"old":1}'}
    if i%29==0: del params[vk+'_b.metal']
    if i%31==0: del params[gk+'_bl3.json']
    ios = 'ios' if i%3 else ''
    targets = [['mac'], ['ios'], ['ios','mac'], []][i%4]
    vr = {'stage':'vs'}
    samples = [(vk,'ok','',vr), (pk,'ok','',{'stage':'ps','per_vertex':[1,i%5,3]})]
    def compile_metal(label,path,lib):
        trace.append(('compile',label,lib,hashlib.sha256(Path(path).read_bytes()).hexdigest()))
        if i%11==0: raise subprocess.CalledProcessError(1,'synthetic')
    env = dict(collections=collections,os=os,json=json,subprocess=subprocess,dmsh_mesh=dmsh_mesh,
        dmsh_pull=dmsh_pull,dmsh_rewrite=dmsh_rewrite,dmsh_pvm=dmsh_pvm,_feo_shader=bridge,
        cf=SimpleNamespace(ThreadPoolExecutor=Pool,as_completed=iter),NJ=1,IOSOUT=ios,TARGETS=targets,
        dmsh_chain=SimpleNamespace(mesh_pairs=lambda *_:{(vk,gk)},
                                   asked_mesh_pairs=lambda *_:{(vk,gk)} if i%2 else set()),
        output=lambda label,name:params.get(name),stage_dir=lambda label:label,w='.',
        MTL=SimpleNamespace(compile=compile_metal),GAME=None,dm_dir=None,res=samples,
        PAIRS={vk:{pk}},SOURCE_ONLY=False,commit=lambda **kw:trace.append(('commit',kw)),
        atomic_json=lambda path,obj:trace.append(('write',path,obj)),
        progress=lambda *a,**kw:trace.append(('progress',a,kw)),
        print=lambda *a,**kw:trace.append(('message',a,kw)))
    exec(program,env)
    assert not list(Path('.').glob('*.metal'))
    return env['MESH_STATS'],env['PVM_STATS'],trace,vr

totals=[0,0]
for i in range(320):
    row=trial(i)
    for j in range(2): totals[j]+=row[j]['built']
    print(json.dumps(row,separators=(',',':')))
assert min(totals)>100, totals
if installed: assert calls['pair']>256 and calls['vertex']>256,calls
"#;

fn run(h: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let output = h.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} mesh products failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_mesh_output() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let reference = run(&h, "reference")?;
    let installed = run(&h, "installed")?;
    ensure!(
        reference.lines().count() == 320 && installed.lines().count() == 320,
        "Missing mesh output trials"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Mesh output differs at {i}");
    }
    println!("320 paired mesh and fallback library traces matched");
    Ok(())
}
