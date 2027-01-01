//! Synthetic RT plans, resource bindings and Metal visible-function shards.
//! The pinned shard assembler runs with pre-rewritten input. No compiler,
//! package, target runtime or GPU is needed to generate the fixtures.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, json, sys
from pathlib import Path

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_abi as abi, dmsh_rt_compile as rt
from dmsh_rt_build import BuiltJob, PlannedModule, PlannedEntry, PlannedRodataTarget, ResourceLayout

assert Path(rt.__file__) == tools / 'dmsh_rt_compile.py'
installed = sys.argv[2] == 'installed'
if installed:
    calls = collections.Counter()
    bridge = rt._feo_shader
    def audit(stage, action, **fields):
        assert stage == 'rt_compile'
        calls[action] += 1
        return bridge(stage, action, **fields)
    rt._feo_shader = audit

def attempt(fn, *args, **kwargs):
    try: return fn(*args, **kwargs)
    except (ValueError, KeyError) as e: return [type(e).__name__, str(e)]

def plan_for(i):
    offset = 320 + 8*i
    modules = []
    for j in range(1+i%4):
        address = 256*j
        n = 1+((i+j)%3)
        entries = tuple(PlannedEntry(address+16*k, 1+5*i+3*j+k, j, j%3, 16*i, j, k)
                        for k in range(n))
        key = (1<<64) - 1 - i*4 - j
        modules.append(PlannedModule(key, address, 64, 'ctl', 'meta', 'src', entries))
    layout = tuple(ResourceLayout(name, 3, size, 8, off, b'', (i, 0, 0))
                   for name, size, off in [('coreParams', 320, 0), ('descriptorBaseArray', 5168, offset)])
    targets = tuple(PlannedRodataTarget(modules[0].key, k*8) for k in range(i%5))
    return BuiltJob(bytes([i])*96, tuple(modules), (), layout, bytes([i, 0xff]), 64+16*i,
                    128*(i%3), targets)

def metadata(plan, i):
    entries = plan.rt['entries']
    base = abi.RT_MEMBERSHIP + max(e['id'] for e in entries)//32 + 1
    slots = {str(m.address): sorted({i%32, 31-i%32, j}) for j,m in enumerate(plan.modules)}
    count = len(plan.rodata_targets)
    runtime = dict(version=1, scene_binding=1, parameters_binding=2, errors_binding=3, instance_sbt_binding=4,
                   core_offset=0, descriptor_offset=plan.rt['descriptor_offset'], local_bytes=plan.local_memory_bytes,
                   image_class_base=abi.RT_IMAGE_CLASSES, membership_base=abi.RT_MEMBERSHIP,
                   local_bias=abi.RT_LOCAL_BIAS, entries=entries, parameter_words=(base + 2*count + 3)&~3,
                   as_slots_by_module=slots)
    if i%2 or count: runtime.update(rodata_base=base, rodata_targets=count)
    if i%2 or plan.native_stack_bytes: runtime['native_stack_bytes'] = plan.native_stack_bytes
    return dict(rt=runtime, notes=['synthetic λ'+str(i)], sbufs=[], textures=[], images=[],
                cbufs=[dict(slot=0, fixed=i),dict(slot=3, fixed=i+4)])

def descriptor(rows):
    return 'struct spvDescriptorSetBuffer0\n{\n'+''.join(
        f'    {ty} {name} [[id({j})]];\n' for j,(ty,name) in enumerate(rows))+'};\n'

def checks(i, key, plan):
    res = metadata(plan, i)
    offset = plan.rt['descriptor_offset']
    base = (offset + abi.RT_DESCRIPTOR_HANDLES + abi.C2_IMG)//4
    slot = i%abi.RT_IMAGE_SLOTS
    word = base + slot*abi.C2_ROW//4
    handle = [word, 1<<28 | word<<14, 2<<28 | word<<14 | word, 3<<28 | 1<<14 | word][i%4]
    image = f'cp_i2d_cb3_{handle:X}_R32Uint'
    bad = [word + 1, 1<<28 | word<<14 | (base+(slot+1)%8*2), 4<<28, 1<<32][i%4]
    names = [image, f'cp_i3d_cb3_{bad:X}', f'cp_i_cb4_{word:X}', 'cp_i_tcb_00',
             f'cp_i1d_cb003_{word:X}', f'cp_i_cb3_{word:X}b']
    slots = [attempt(rt._image_slot, n, offset, key) for n in names]
    assert slots[0] == slot, slots
    rows = [('constant Support*','support_buffer'), ('instance_acceleration_structure','rt_scene'),
            ('constant Params*','rt_dispatch'), ('device Errors*','rt_errors'),
            ('const device uint*','rt_instance_sbt'), ('constant Bank0*','cp_c0'),
            ('constant Bank3*','cp_c3'), ('visible_function_table<void()>','rt_vft'),
            ('texture2d<uint, access::write>',image)]
    prefix = ''
    if i%2:
        pool = 'cp_i_cb0_40000000'
        prefix = 'struct spvPool_'+pool+' { uint n; ulong seen; array<texture2d<float>, 1> e; };\n'
        rows.append(('constant spvPool_'+pool+'*',pool))
    if i%3:
        rows += [('device RawMap*', 'cp_s0'), ('device RawLog*', 'cp_s1')]
        res['sbufs'] = [dict(binding=j, slot=j, cb_slot=abi.GMEM_MAP_CB_SLOT, cb_offset=off, flags=j)
                        for j,off in enumerate((0,abi.GMEM_LOG_CB_OFFSET))]
    source = prefix + descriptor(rows) + f'kernel void entry_{i}()\n{{\n}}\n'
    if i%4: source += image+'.atomic_load();\n'
    valid = rt.bindings(source,res,offset,key=key)
    assert valid[8]['reg'] == slot and 'off' not in valid[8]
    invalid = [attempt(rt.bindings, descriptor([('device Unknown*', n)]), res, offset,key=key)
               for n in ('cp_c4','cp_i_cb3_0001','unknown_'+str(i),'cp_s9','cp_t2d_cb3_15C')]
    visible = None if i%2 else ['dmsh_rt_entry_'+str(i)]
    refl = rt.reflection(plan,source,res,'chain',key=key,visible_functions=visible)
    assert refl['bindings'] == valid and refl['rt']['catalog'] == plan.manifest
    field = ['entries','local_bytes','scene_binding','rodata_base','rodata_targets',
             'version','native_stack_bytes','image_class_base','membership_base',
             'core_offset','local_bias','descriptor_offset','parameter_words'][i%13]
    broken = [dict(res,rt=dict(res['rt'], **{field:-1})), dict(res,rt=None),
              dict(res,notes=['translator: Failed to find handle source '+str(i)])]
    for val in (None, {}, dict(res['rt']['as_slots_by_module'],extra=[]),
                {**res['rt']['as_slots_by_module'], '0': [[32], [-1], [True], [2,1], [3,3], 0][i%6]}):
        broken.append(dict(res,rt=dict(res['rt'],as_slots_by_module=val)))
    errors = [attempt(rt.reflection,plan,source,r,'chain',key=key) for r in broken]
    errors.append(attempt(rt.reflection,plan,'',res,'chain',key=key))
    assert all(x[0]=='ValueError' for x in invalid+errors)
    return slots, invalid, refl, errors

# Replace the external SPIRV-Cross command and worker scheduling only. Both
# compilers receive exactly the same MSL text and write the real output units.
class Inline:
    def __init__(self, **options): pass
    def __enter__(self): return self
    def __exit__(self, *exc): pass
    def map(self, fn, rows): return map(fn, rows)

rt.ProcessPoolExecutor = rt.ThreadPoolExecutor = Inline
rt._run = lambda *args, **kwargs: None
work = Path('rt-units')
work.mkdir(exist_ok=True)

def assemble(i,key,bad=False):
    prefix = '#include <metal_stdlib>\nusing namespace metal;\n'
    desc = descriptor([('constant uint*','cp_c0')])
    binding = 'constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]]'
    invocation = 'uint gl_SubgroupInvocationID [[thread_index_in_simdgroup]]'
    local = 'uint3 gl_LocalInvocationID [[thread_position_in_threadgroup]]'
    common = binding + (', '+invocation if i&1 else '')
    n, tg, fault = f'_{i+11}', f'_{i+500}', f'_{i+800}'
    stubs = 'static inline void dmsh_rt_entry_1() {}\nvoid dmsh_rt_entry_12() { }\n'
    driver = prefix+desc+stubs+'kernel void main0('+common+')\n{\n'
    driver += f'    uint {n} = 5u;\n    uint4 {n}7;\n    {n} = s.{n};\n    {n}7.x = {n};\n'
    driver += f'    spvUnsafeArray<uint, 1> {fault};\n    {fault}[0] = {i}u;\n'
    if i&4 and i&8: driver += f'    threadgroup uint {tg};\n'
    driver += '    dmsh_rt_entry_1();\n    dmsh_rt_entry_12();\n}\n'
    shards = [dict(name='driver',file='driver.spv')]
    sources = {'driver':driver}
    for j,numbers in enumerate(([12, 1], [2])):
        name = f'shard_{i}_{j}'
        funcs = [f'dmsh_rt_entry_{k}' for k in numbers]
        shards.append(dict(name=name,file=name+'.spv',funcs=funcs))
        src = prefix
        if j == 0:
            src += 'template<typename T, size_t Num>\nstruct spvUnsafeArray\n{\n    T elements[Num];\n};\n'
            src += f'struct _{i+2000} {{ uint field; }};\n'
            ty = 'raytracing::instance_acceleration_structure' if i&2 else 'uint'
            src += descriptor([(ty,'rt_scene'),('constant uint*','cp_c0'),(f'device _{i+2000}*','rt_errors')])
        elif i&16:
            src += 'struct spvPool_resource { uint n; };\n'
            src += descriptor([('constant spvPool_resource*','pool')])
        src += f'uint helper_{j}(uint a)\n{{ return a + {i}u; }}\n'
        src += 'static void dmsh_rt_entry_400() {}\n'
        for fn in reversed(funcs):
            attr = ['static ', 'inline ', 'static inline __attribute__((always_inline))\n', ''][i%4]
            src += f'{attr}void {fn}(thread uint& value)\n{{\n    value = {i}u;\n}}\n'
        if i&32: src += '[[max_total_threads_per_threadgroup(32)]]\n'
        src += 'kernel void main0('+binding+', '+invocation+(', '+local if i&64 else '')+')\n{\n'
        src += f'    uint {n} = 0u;\n'
        if not (bad and i%5==3): src += f'    spvUnsafeArray<uint, 1> {fault};\n'
        if i&4: src += f'    threadgroup uint {tg};\n'
        if i&8: src += '    uint4 gl_SubgroupLtMask;\n'
        args = [n, fault, 'gl_SubgroupInvocationID', 'spvDescriptorSet0', '4u']
        if i&4: args.append(tg)
        for fn in funcs:
            src += f"    {fn}({', '.join(args) if i%7 else ''});\n"
        sources[name] = src+'}\n'
    dispatch = bool(i&128)
    if bad:
        if i%5==0: sources[name]='malformed'
        if i%5==1: sources[name]=sources[name].replace('void dmsh_rt_entry_2','void missing')
        if i%5==2: sources['driver']=desc
        if i%5==3: dispatch=True
        if i%5==4: sources[name]=sources[name].replace('    dmsh_rt_entry_2(', '    other(')
    rt._rewrite_file = lambda path: sources[Path(path).name.split('.')[0]]
    result = attempt(rt._build_sharded_vft,work,shards,cross='unused',targets=set(),
                     outputs={},key=key,vft_dispatch=dispatch)
    if bad:
        assert result[0]==('KeyError' if i%5==4 else 'ValueError')
        return result
    driver,visible = result
    assert visible == ['dmsh_rt_entry_1','dmsh_rt_entry_2','dmsh_rt_entry_12']
    assert (work/'vft/driver.metal').read_text() == driver
    return result, [(work/'vft'/(s['name']+'.metal')).read_text() for s in shards[1:]]

for i in range(256):
    plan = plan_for(i)
    library = rt.library_key(plan.fingerprint)
    key = library if i%2 else rt.KEY
    assert rt.is_rt_key(library)
    index = rt.index_document(iter([(library, plan),(rt.KEY,plan),(rt.KEY,plan_for(255-i))]),'λ')
    assert list(index['libraries']) == sorted(index['libraries'])
    digest = rt.cache_digest(plan,bytes([0xff,i]),'λ'+str(i),bytes([i,0,1]),key=key)
    job = rt.translator_job(plan,f'job-{i}',debug=bool(i&1),reduced=bool(i&2),key=key)
    row = [index,digest,job,checks(i,key,plan),assemble(i,key),assemble(i,key,True)]
    print(json.dumps(row,separators=(',',':')))
if installed:
    for action in ('library','index','cache','job','image','bindings','reflection','vft'):
        assert calls[action] >= 256, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} RT compiler probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_rt_compile() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-rt-compile", "dm/gfx/tools/dmsh_rt_compile.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete RT compiler comparison"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "RT compiler differs in case {i}");
    }
    println!(
        "256 RT compiler rounds passed for jobs, cache digests, images, reflection and Metal shards"
    );
    Ok(())
}
