//! Compare Vulkan layout fingerprints, bytecode patches, tool arguments and
//! all emitted MSL files. Reflection and SPIRV-Cross are synthetic on both
//! sides, so the checks do not require a compiler, GPU, or game installation.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import hashlib, json, struct, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

tools = Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0, str(tools))
import vk_shaders as vk
assert Path(vk.__file__).samefile(tools/'vk_shaders.py')
if sys.argv[2] == 'installed':
    assert hasattr(vk, '_vk_layout')

def layouts(i):
    name = f'Payload{i}'
    fields = [{'name': '_v', 'location': i % 33}, {'name': 'q', 'location': (i*5) % 21}, {'name':'dropped'}]
    typ = ['int','uint','float'][(i//4)%3] + ['', '2', '3', '4'][i%4]
    head = ['float4 gl_Position;', 'float gl_PointSize;', 'float2 q;', 'uint3 gl_CullDistance;',
            'spvUnsafeArray<float, 2> gl_ClipDistance;', 'float3 unknown;', 'half4 q;', 'uint gl_Position;'][(i//12)%8]
    suffix = ['m_v;', '_v;', 'q;', 'missing;', '_v;  '][(i//3)%5]
    count = (i*3 + i//7) % 8
    member = f'spvUnsafeArray<{typ}, {count}> {suffix}' if i%5 else f'{typ} {suffix}'
    if i % 23 == 3: member = 'spvUnsafeArray<float2 q;'
    sep = ['\n', '\r\n', '\r', '\u2028'][i%4]
    body = head + sep + '\t' + member
    if i % 13 == 0: body = ''
    if i % 17 == 0: body = f'{typ} m_v;'
    source = f'struct {name}_other {{ int x; }};\nstruct {name}{{\n   {body}\n}};'
    if i % 29 == 0: source = ''
    a = vk.tess_layout(source, name, fields)
    b = vk.geom_capture_layout(source, name, fields)
    assert a is None or isinstance(a, tuple)
    assert b is None or isinstance(b, str)
    return a, b

def op(code,*args):
    return [((len(args)+1)<<16)|code,*args]

def module(i):
    stage = ['vert','frag','comp','tesc','tese','geom'][i%6]
    group, v = (i//6)%16, i//96
    eps = {'name':'VSMain', 'mode':stage, 'workgroup_size':[i+1,4,1]}
    if i % 47 == 2: eps['workgroup_size_is_spec_constant_id'] = [False,True,False]
    interface = [{'name':'_a','location':i%12}, {'name':'b','location':15}]
    refl = {'entryPoints':[eps], 'inputs':interface, 'outputs':interface}
    words = [vk.MAGIC, 0x10000, 0, 512, 0] + op(15, i%6, 101, 0x6e69616d, 0)
    if stage == 'tesc':
        words += op(16,101,26,33 if v == 4 else 2+i%31)
        words += op(16,101,22 if v%2 else 24) + op(16,101,1+v%3) + op(16,101,4+v%2)
    kinds = dict(u='ubos', b='ssbos', t='separate_images', r='images', s='separate_samplers', c='textures')
    profiles = [
        [],
        [('u',0,3,1), ('u',0,3,1), ('b',2,2,2)],
        [('u',1,80,1), ('s',1,0,64), ('t',2,7,40), ('u',4,1,1)],
        [('c',0,1,19)],
        [('t',1,0,4), ('s',2,7,3), ('c',3,0,2)],
        [('u',7,0,33), ('b',7,1,1)],
        [('b',0,0,21)],
        [('u',0,0,28)],
        [('r',1,0,20), ('t',3,1,20)],
        [('u',s,0,1) for s in range(33)],
        [('t',2,1,0)],
        [('s',2,1,1)],
        [('t',0,0,18), ('c',1,3,1)],
        [('u',s,0,14) for s in range(3)],
        [('s',s,0,18) for s in range(8)],
        [('b',4,7,1), ('t',0,0,2), ('s',2,3,1)],
    ]
    for j,(k,s,b,n) in enumerate(profiles[group]):
        var = 90-j
        dims = [2,3] if group==10 and v%2 else [n]
        entry = {'name':f'resource{j}', 'binding':b}
        if s: entry['set']=s
        if n!=1: entry['array']=dims
        refl.setdefault(kinds[k],[]).append(entry)
        words += op(71,var,33,b)
        if s or j%2: words += op(71,var,34,s)
    words += op(71,212,33,200)
    if v%2 or group==11:
        refl['push_constants'] = [{'type':'p'}] * (2 if group==11 else 1)
        refl['types'] = {'p': {'name':'P.C-Block'}}
    return stage, words, refl

def metal(i, args, stage):
    v = i//96
    name = args[args.index('--rename-entry-point') + 2]
    capture = '--msl-vertex-for-tessellation' in args
    fields = ['constant uint& u [[buffer(0)]]', 'texture2d<float> t [[texture(0)]]',
              'sampler s [[sampler(0)]]', 'texture2d<float> t4 [[texture(4)]]']
    if v != 5: fields += ['constant P_C_Block& pc [[buffer(100)]]']
    if v % 3: fields += ['constant uint& y [[buffer(1)]]']
    if capture and v != 4: fields += ['uint z [[buffer(28)]]']
    src, body = '', 'fast::min(a,b); fast::normalize(uv); notfast::max(c,d);'
    if v == 0: body = 'return;'
    if '--msl-argument-buffers' in args:
        discrete = {int(args[j+1]) for j,t in enumerate(args) if t=='--msl-discrete-descriptor-set'}
        for s in sorted(set(range(8))-discrete):
            members = ' '.join(f'uint member{j} [[id({j})]];' for j in (0,1,33,40,64))
            src += f'struct spvDescriptorSetBuffer{s} {{\n{members}\n}};\n'
            if v != 4: fields += [f'constant X& spvDescriptorSet{s} [[buffer(999)]]']
        dynamic = [(args[j+1],args[j+2]) for j,t in enumerate(args) if t=='--msl-dynamic-buffer']
        if dynamic and v != 5:
            fields.append('constant uint* spvDynamicOffsets [[buffer(12)]]')
            for j,(s,k) in enumerate(dynamic[::-1]):
                body += f'spvDescriptorSet{s}.member{k} + spvDynamicOffsets[{11+j}];' * 2
    if stage == 'frag':
        kind = 'uint4' if v == 2 else 'float4'
        src += f'struct Out {{ float4 x [[color(0)]]; {kind} y [[color(1)]]; }};\n'
    if stage == 'geom': src += '\nvoid spvSetMeshOutputsEXT() {}\n'
    if stage in ('tesc','tese') or capture:
        vec = 'half3' if v == 3 else 'float3'
        members = f'\n {vec} m_a;\n spvUnsafeArray<uint2, 2> b;\n'
        if capture and v == 1: members += 'float4 gl_Position;\n'
        for suffix in ('out',) if capture else ('in','out','patchIn','patchOut'):
            if not suffix.startswith('patch') or v%2:
                src += f'struct {name}_{suffix} {{{members}}};\n'
        if stage == 'tese':
            domain = 'triangle' if v % 2 else 'quad'
            src += f'[[ patch({domain}, 0) ]]\n'
            if v != 4: body += 'gl_PrimitiveID * 0;'
    if i%97 == 6: name = 'absent'
    return src + f'void {name}(' + ',\n'.join(fields) + ') {\n ' + body + '\n}\n'

def worker(i):
    stage, words, reflection = module(i)
    key = f'unit{i}'
    calls = []
    def cross(args, **kwargs):
        calls.append((args[1:], kwargs))
        if '--reflect' in args: return SimpleNamespace(stdout=json.dumps(reflection))
        if '--eliminate-dead-functions' in args: return SimpleNamespace(returncode=0)
        if i%89 == 18 or ('--msl-vertex-for-tessellation' in args and i%13==0):
            return SimpleNamespace(returncode=1,stderr=' synthetic failure ')
        Path(args[args.index('--output')+1]).write_text(metal(i,args,stage))
        return SimpleNamespace(returncode=0)
    def lower(data, *, geom_set):
        calls.append(('geom',geom_set))
        if i%17==0: return None,'unsupported'
        return data, vk.vk_geom.GeomInfo(3, ['points','lines','triangles'][(i//6)%3], 8, 6, 1)
    with patch.object(vk.subprocess, 'run', side_effect=cross), \
         patch.object(vk.shutil, 'which', return_value='spirv-opt'), \
         patch.object(vk.vk_geom, 'lower_geometry_to_mesh', side_effect=lower):
        try:
            result = vk.one((key,'/fixture.spv',b''), '.', words=words, isolate=(i%17==2),
                            tess_points=() if i//96==5 else (3,7), has_geom=True)
        except SystemExit as error:
            result = str(error)
    files = [(p.name, hashlib.sha256(p.read_bytes()).hexdigest()) for p in sorted(Path('.').glob(key+'*'))]
    digest = hashlib.sha256(repr((calls,words,files)).encode()).hexdigest()
    return result,digest

for i in range(576):
    print(i, layouts(i), worker(i))
"#;

#[test]
#[ignore = "requires pinned and installed Vulkan shader tools"]
fn vulkan_layout() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-vk", "dm/gfx/tools/vk_shaders.py"),
    ])?;
    let run = |mode| -> Result<String> {
        let d = tempfile::tempdir()?;
        let output = h.command(d.path(), CASES, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows = String::from_utf8(output.stdout)?;
        ensure!(
            rows.lines().count() == 576,
            "Missing {mode} Vulkan layout rows"
        );
        Ok(rows)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b);
    }
    println!("576 Vulkan record layouts and 576 translation plans matched");
    Ok(())
}
