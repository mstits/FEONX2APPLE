//! Compare every emitted word and the worker's SPIRV-Cross handoff. Keep
//! the pinned diagnostic byte API separately callable outside the worker.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
from pathlib import Path
from types import SimpleNamespace
from collections import Counter
import ast, hashlib, json, os, random, struct, sys
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_wrap
installed = sys.argv[2]=='installed'
if installed:
    from dmsh_abi import _feo_shader as bridge
    calls = Counter()
    def _feo_shader(stage, action, **fields):
        assert stage=='wrap'
        calls[action] += 1
        return bridge(stage, action, **fields)
    dmsh_wrap._feo_shader = _feo_shader
tree = ast.parse((tools/'dmsh_build.py').read_text())
worker = next(n for n in tree.body if isinstance(n,ast.FunctionDef) and n.name=='cross_msl')
if installed:
    assert not any(isinstance(n,ast.ImportFrom) and n.module=='dmsh_wrap' for n in ast.walk(worker))
exec(compile(ast.Module([worker], []),'dmsh_build.py','exec'),globals())

SPIRV_CROSS,XC='synthetic-cross',['--msl','--msl-version','30200']
path = Path('arithmetic λ.spv')
def cross(args, capture_output, text):
    assert args==[SPIRV_CROSS,*XC,path,'--output','out.metal']
    assert capture_output and text
    return path.read_bytes()
dmsh_pch=SimpleNamespace(spawn_run=cross)

def op(code,*args):
    return [((len(args)+1)<<16)|code,*args]

def encode(words):
    return struct.pack('<%dI'%len(words),*words)

def trial(i):
    width=[8,16,32,64][i%4]
    n=2+i%3
    types=op(21,1,width,1)+op(23,2,1,n)+op(21,3,32,0)
    if i&4: types+=op(21,4,width,0)
    if i&8: types+=op(23,5,4 if i&4 else 3,n)
    if i&16: types+=op(21,6,width,1)+op(23,7,6,n)
    if i&32: types+=op(23,8,6 if i&16 else 1,n)
    head=[0x07230203,0x10300,0,1024+i,0]
    body=[]
    for k in range(1+(i*7)%37):
        code=[126,128,130,132,196,134,135,197][(i+k)%8]
        ty=3 if i%13==0 else rng.choice([1,2,3,4,5,6,7,8])
        args=[ty,100+k,rng.randrange(10,20)]
        if code!=126: args.append(rng.randrange(20,30))
        body+=op(code,*args)
    if i%17==0: body+=op(21,90,32,1)
    lead=types+op(0)+op(19,9)
    fn=op(54,9,80,0,10)+op(248,81)
    end=op(253)+op(56)
    words=head+lead+fn+body+end
    if i&64: words+=fn+op(126,2,180,20)+end
    return head,types,words

rng=random.Random(46151)
for i in range(512):
    head,types,words=trial(i)
    raw=encode(words)
    out=dmsh_wrap.wrap_signed_integers(raw)
    assert isinstance(out,bytes)
    if out==raw: assert out is raw
    for SOURCE_ONLY in (False,True):
        path.write_bytes(raw)
        assert cross_msl(path,'out.metal')==(out if SOURCE_ONLY else raw)
    invalid=[head+types+[0],head+types+[(60000<<16)|i],head+op(21,1,32),head+op(23,4,1,2,4),
             head+op(21,1,32,1)+op(126,1,2,3),head+op(128),
             head+op(21,1,32,1)+op(128,1,2),head+op(21,1,32,1)+op(128,1,2,3),
             head[:i%4]][i%9]
    data=encode(invalid) if i%10 else raw + b'!'
    try: dmsh_wrap.wrap_signed_integers(data)
    except (ValueError, IndexError, struct.error) as exc:
        error=[type(exc).__name__,str(exc)]
    else: raise AssertionError(i)
    path.write_bytes(data)
    try: cross_msl(path,'out.metal')
    except (ValueError, IndexError, struct.error) as exc:
        assert str(exc)==error[1]
    else: raise AssertionError(i)
    assert path.read_bytes()==data
    print(json.dumps([i,len(out),hashlib.sha256(out).hexdigest(),error]))
if installed:
    assert calls==dict(file=1024,bytes=1024), calls
"#;

#[test]
#[ignore = "requires pinned and installed Mac shader tools"]
fn shader_wrap() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
        (".feo-shader-wrap", "dm/gfx/tools/dmsh_wrap.py"),
    ])?;
    let run = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let a = run("reference")?;
    let b = run("installed")?;
    ensure!(
        a.lines().count() == 512 && b.lines().count() == 512,
        "Incomplete SPIR-V rewrite probe"
    );
    for (i, (left, right)) in a.lines().zip(b.lines()).enumerate() {
        assert_eq!(left, right, "SPIR-V arithmetic trial {i}");
    }
    println!("512 runtime and offline shader stages and 512 malformed modules matched");
    Ok(())
}
