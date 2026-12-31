//! Compare both depth conventions, stage layout, reflection and refusals.
//! No graphics hardware, compiler or shader binaries are required.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
from pathlib import Path
from collections import Counter
import hashlib, json, random, struct, sys
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0,str(tools))
import dmsh_meshstage as ms
assert Path(ms.__file__) == tools / 'dmsh_meshstage.py'
installed = sys.argv[2] == 'installed'
if installed:
    run, calls = ms._feo_shader, Counter()
    def observed(stage,action,**fields):
        assert stage == 'meshstage'
        calls[action] += 1
        return run(stage,action,**fields)
    observed.reads = run.reads
    ms._feo_shader = observed

def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()

def facts(i, task):
    ctl = bytearray(128)
    area = bytearray(256)
    threads = [32,32,26,64][i%4]
    payload = [0,1,4,15,16,31,16384,16385,27904,65535][(i//4)%10]
    max_v = [1,32,33,160,256,257,0][i%7]
    max_p = [1,0,126,128,512,513][i%6]
    ctl[0x56] = 6 if task else 7
    has_task = i%3 != 0
    struct.pack_into('<HHHBBHHIB',ctl,0x58,threads,payload,i*3,has_task,
                     [0,1,2,3,4][i%5],max_v,max_p,128,0x80 if i%3 else 0)
    area[0x35] = [0xf0,0x18,0xc0,0,0xf8][(i//5)%5]
    for p in range(1+i%9):
        area[0x36+(7*p)%16]=rng.randrange(256)
        if i%11:
            area[128+0x36+(3*p)%16]=rng.randrange(256)
    struct.pack_into('<H',area,128+0x34,rng.randrange(4096))
    info = ms.info(ctl,area)
    if not task:
        assert info['vertex']==ms.sph_outputs(area)
        assert info['primitive_builtins']==(ms.sph_system(area[128:]) if ctl[0x68] else [])
    return info, ms.memory(info)

def kernel(i, info, words):
    lid = 'uint3 lane [[thread_position_in_threadgroup]]'
    tg = 'uint group [[threadgroup_position_in_grid]]'
    buf = 'constant spvUnsafeArray<uint, 4>& data [[buffer(0)]]'
    args = [[], [lid],[tg,buf],[lid,tg,buf],[buf,lid.replace('uint3','uint')],[buf,tg.replace('uint','uint3')]][i%6]
    if i%37 == 0: args += ['uint&']
    prefix = ('// synthetic π %d\nthreadgroup uint& operator [] (size_t pos) threadgroup\n\n'
              'void store(threadgroup uchar* dst) { threadgroup_barrier(mem_flags::mem_threadgroup); }\n'
              'void load() { threadgroup_barrier(mem_flags::mem_device | mem_flags::mem_threadgroup); }\n')%i
    head = 'kernel void main0('+', '.join(args)+')\n{\n'
    if i%3: head += '    uint _7 = 0u;\n'
    if i%11 == 0: head += '    float a = 1.0; \n'
    if i%29 == 0: head += '    threadgroup uint _9;\n'
    head += f'    threadgroup spvUnsafeArray<uint, {words}> stage_{i};\n'
    if i%4:
        in_words = ms.payload_words(info) + (i%7==0)
        head += f'    threadgroup spvUnsafeArray<uint, {in_words}> state;\n'
    body = ['state[0] = 1u;', 'sink(state);', 'helper(thing.state);','helper(_state);',
            'void_name(state [0]);','helper(state, x);'][i%6]
    return prefix + head + '    '+body+'\n    if (a) return;\n}\n'

def stage(source,info,reads):
    copy = dict(info)
    try:
        src = ms.to_stage(source,copy,reads)
        output = (len(src),digest(src))
    except ValueError as exc:
        output = ('error', str(exc))
    return output, copy.get('prim'), copy.get('spill')

rng = random.Random(97314)
for i in range(512):
    info, mem = facts(i,False)
    task, tm = facts(i,True)
    reads = [None,{},ms.pixel_reads(rng.randbytes(128)),{1:i%16,4:8,28:5}][i%4]
    words = [mem[1]//4,1499,1500,1501,4096,4097,7][(i//2)%7]
    source = kernel(i,info,words)
    tsource = kernel(i,task,tm[1]//4)
    assert ms._device(ms._device(source)) == ms._device(source)
    # Also force a valid position and counts for every layout.
    normalized = dict(info, max_v=1+i%256, max_p=1+i%512, verts=1+i%3)
    if not any(n is None for n,c in normalized['vertex']):
        normalized['vertex'] = [(None,0)] + normalized['vertex']
    simple = f'kernel void main0()\n{{\n    threadgroup spvUnsafeArray<uint, {words}> _0;\n}}\n'
    valid = stage(simple,normalized,reads)
    assert valid[0][0] != 'error'
    code = bytearray(rng.randbytes(32 + i%31))
    if i%2: struct.pack_into('<H',code,16,[0x984,0x388,0x988,0x38c,0x98c,0xf8c,0x7988][i%7])
    print(json.dumps([i,sorted(info.items()),sorted(task.items()),mem,tm,reads,ms.own_shared(code),digest(ms._device(source)),stage(source,info,reads),
                      stage(tsource,task,None),valid],separators=(',',':')))
if installed:
    assert calls['info']==1024 and calls['outputs']==512 and calls['shared']==512, calls
    assert calls['stage']==1536 and calls['memory']==1024 and calls['device']==2048, calls
"#;

#[test]
#[ignore = "requires the pinned and installed shader chain"]
fn shader_meshstage() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-meshstage", "dm/gfx/tools/dmsh_meshstage.py"),
    ])?;
    let run = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode} mesh lowering failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 512 && installed.lines().count() == 512,
        "Incomplete mesh stage trials"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Mesh stage mismatch at trial {i}");
    }
    println!("1,536 task and mesh stage lowerings and 1,024 memory layouts matched");
    Ok(())
}
