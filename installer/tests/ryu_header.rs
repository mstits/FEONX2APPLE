//! Exercise the pinned and installed job builder and mesh partner selector
//! with generated NVN and NVN2 graphics headers, without running a title.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, collections, hashlib, json, os, random, re, struct, sys
from pathlib import Path
from types import SimpleNamespace
tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
import dmsh_ampere, dmsh_meshstage
installed = sys.argv[2]=='installed'
calls = collections.Counter()
if installed:
    from dmsh_abi import _feo_shader
    def watch(name):
        run = getattr(_feo_shader,name)
        def f(*args):
            calls[name] += 1
            return run(*args)
        setattr(_feo_shader,name,f)
    for name in ('pixel','reads','local'): watch(name)
source=(tools/'dmsh_build.py').read_text()
need = {'job_for','unity_acescc_lut','early_fragment_tests','early_killer','early_flag',
        'kills_pixels','ps_omap','partner_reads'}
for node in ast.parse(source).body:
    if isinstance(node,ast.FunctionDef) and node.name in need:
        exec(compile(ast.Module([node],[]),'dmsh_build.py','exec'))
FACTS={}
# Stub mesh layout decisions only. job_for still reads the task SPH and
# computes its own 'lmem', writes instructions, strips the header and sets arch.
dmsh_meshstage.info = lambda ctl, code: dict(kind='ts', threads=4)
dmsh_meshstage.memory = lambda mesh: ({},8)
dmsh_meshstage.own_shared = lambda code: False
PAIRS={'mesh':['ps','extra']}
loc={'ps'}
def rec_of(key): return 'ps',rec
def output(platform,file): return b'[[user(locn3)]]' if file.startswith('extra') else None

def fields(ctl,code):
    return [early_fragment_tests(ctl,code), early_flag(ctl,code),
            kills_pixels(code), early_killer(ctl,code),ps_omap(code)]
def job(stage,rec):
    key=stage + '_job'
    result, constants=job_for(key,stage,rec,'.')
    return result, constants.hex(), Path(result['code']).read_bytes().hex()
rng=random.Random(501)
digest=hashlib.sha256()
for i in range(512):
    ampere=bool(i&1)
    control=bytearray(0xc0 if ampere else 0x880)
    struct.pack_into('<II',control,0,0x98761234,0xc9 if ampere else 1)
    control[0x5b if ampere else 0x718] = (i | 1) & 255 if i&2 else 0
    header=bytearray(rng.randbytes(0x80 if ampere else 0x50))
    header[1]=(header[1]&0x43) | (5<<2) | (0x80 if i&4 else 0)
    header[76]=(header[76]&0xfc) | (2 if i&8 else 0) | (i>>5&1)
    if i&16: header[72:76]=b'\0'*4
    pattern = bytes(((i+n)&255 for n in range(32)))
    header[24:56]=pattern
    body = bytes(header) + rng.randbytes(16)
    if not ampere: body = bytes(0x30)+body
    if ampere:
        struct.pack_into('<I',control,0x38,len(body))
        struct.pack_into('<II',control,0x40,len(body),len(body))
    else:
        struct.pack_into('<II',control,0x700,len(body),len(body))
    rec=bytes(0x38)+body+bytes(control)
    rows=[fields(control,header),fields(bytes(control),memoryview(header)),
          fields(control[:i%93],header[:i%81]),job('ps',rec),partner_reads('mesh')]
    if ampere:
        rows.append(job('ts',rec))
    digest.update(json.dumps(rows,sort_keys=True).encode())
if installed:
    assert calls['pixel'] == 512*16 and calls['reads']==512 and calls['local']==256, calls
    for size in range(56):
        try: _feo_shader.reads(bytes(size))
        except IndexError: pass
        else: raise AssertionError(size)
print(digest.hexdigest())
"#;

#[test]
#[ignore = "requires setup and pinned shader tools"]
fn ryu_header() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let run = |mode: &str| -> Result<Vec<u8>> {
        let dir = tempfile::tempdir()?;
        let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    };
    ensure!(
        run("reference")? == run("installed")?,
        "Shader job or paired input map changed"
    );
    println!(
        "512 synthetic fragment jobs and partner input maps and 256 task memory layouts matched"
    );
    Ok(())
}
