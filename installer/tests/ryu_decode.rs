//! Synthetic Maxwell programs compared with the original macOS pipeline.
//! No game, translator process or external compiler is required.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, hashlib, random, struct, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
installed = sys.argv[2] == 'installed'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC, GFX_MAGIC, CS_MAGIC, check, sph_stage, nvn2_ctl

# Execute only the functions, leaving the tools' CLI and profile lookup idle.
def load(file, names):
    src = ast.parse((tools / file).read_text())
    body = [f for f in src.body if isinstance(f, ast.FunctionDef) and f.name in names]
    assert len(body) == len(names)
    exec(compile(ast.Module(body=body,type_ignores=[]),file,'exec'), globals())
load('dmsh_build.py',{'vertex_ab'})
load('shader_split.py',{'glslc_stage','adjacent_shader'})
if installed:
    from dmsh_abi import _feo_shader
    calls = [0,0]
    def wrap(index, f):
        def audit(*args):
            calls[index] += 1
            return f(*args)
        return audit
    _feo_shader.vertex_ab = wrap(0,_feo_shader.vertex_ab)
    _feo_shader.compute_exit = wrap(1,_feo_shader.compute_exit)

def check_link(key, code, ctl, kind):
    before = bytes(code),bytes(ctl)
    try:
        pair = vertex_ab(key, code, ctl)
    except SystemExit as exc:
        assert kind == 'error' and str(exc).startswith('[RED] '+key+':'), exc
        print(str(exc))
    else:
        if kind == 'single':
            assert pair is None
            print('-')
        else:
            assert kind == 'merge'
            image, c1 = pair
            print(len(image),hashlib.sha256(image).hexdigest(),len(c1),hashlib.sha256(c1).hexdigest())
    assert before == (bytes(code),bytes(ctl))

for i in range(256):
    rng = random.Random(i+111)
    key = f'vertex λ {i}'
    a = 0x30
    na, nb = 0x50+32*(1+i%41), 0x50+32*((i*23)%31)
    c = a+na+(i%4)*8
    b = c+(0x30 if i%2 else (i%11)*16)
    body = bytearray(rng.randbytes(b+nb+(i%33)))
    if b-c != 0x30: body[b+nb:] = bytes(i%33)
    body[:4] = GFX_MAGIC
    for h, stage in [(a,0),(b,1)]:
        struct.pack_into('<I',body,h,(rng.getrandbits(32)&~0x3c1f)|1|stage<<10)
    ctl = bytearray(0x760)
    struct.pack_into('<I',ctl,0x700,c)
    struct.pack_into('<6I',ctl,0x748,a,na,0,b,nb,0)
    for g in range(0x80,a+na,32):
        # Control word looks like EXIT. Only the second word should change.
        p = (i + (g>>5))%16
        clear = (0xe30<<52) | (p<<16) | 15
        struct.pack_into('<4Q',body,g,clear,clear,clear^1,(0xe24<<52)|15)
    check_link(key, body, ctl, 'merge')
    bad = bytearray(ctl)
    field = (0x700,0x748,0x74c,0x754,0x758)[i%5]
    struct.pack_into('<I',bad,field,0xffffffff if i&1 else 0)
    check_link(key, bytes(body), bytes(bad), 'error')
    broken = bytearray(body)
    if b-c != 0x30:
        broken.append(1)
    else:
        struct.pack_into('<I',broken,b,0)
    check_link(key,broken,ctl,'error')
    if i%4==0: body[0x31] |= 4
    elif i%4==1: ctl[0x748:] = bytes(24)
    elif i%4==2: del ctl[-1]
    else: del body[0x7f:]
    check_link(key,body,ctl,'single')

for i in range(256):
    ctl = bytearray(0x880)
    ctl[:4] = CTL_MAGIC
    head = CS_MAGIC + bytes(0xfc) if i%4==0 else b''
    n = len(head)+32*(2+i%55)+i%8
    body = bytearray(n)
    body[:len(head)] = head
    pos = len(head) + 8*(1+i%3) + (32 if i%2 else 0)
    body[len(head)]=1
    struct.pack_into('<Q',body,pos,(0xe30<<52)|(i<<16)|(i%32))
    limit = (n, n+7, 0, pos+8, pos+7)[i%5]
    struct.pack_into('<I',ctl,0x20,len(ctl))
    struct.pack_into('<2I',ctl,0x700,limit,n)
    struct.pack_into('<3I',ctl,0x748,64,1,1)
    other = bytearray(body)
    other[pos+7] ^= 0x10
    if i%7 == 0: body[len(head)+7] = 0x80
    if i%7 == 1: body[len(head)+39] = 0x80
    if i%7 == 2: other[pos+7] ^= 0x10
    if i%7 == 3: struct.pack_into('<Q',other,len(head),0xe30<<52)
    left,right = (body,other) if i%2 else (other,body)
    got = adjacent_shader(bytes(left+ctl+right),n,require_compute_exit=bool(i&2))
    if got:
        pos,st,h,data = got
        assert h == ctl and st == 'cs'
        print(pos,hashlib.sha256(data).hexdigest())
    else: print('-')
if installed:
    assert calls[0] >= 768 and calls[1] >= 256, calls
"#;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn maxwell_control_flow() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let run = |mode: &str| -> Result<Vec<u8>> {
        let work = tempfile::tempdir()?;
        let out = h.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        ensure!(
            out.stdout.iter().filter(|&&b| b == b'\n').count() == 1280,
            "Incomplete Maxwell fixtures"
        );
        Ok(out.stdout)
    };
    ensure!(
        run("reference")? == run("installed")?,
        "Maxwell shader linking or compute selection changed"
    );
    println!("256 linked shaders, 768 single/invalid pairs and 256 compute selections matched");
    Ok(())
}
