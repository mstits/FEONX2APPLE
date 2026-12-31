//! Exercise geometry classification and subgroup lowering independently of
//! the command-line shader builder and profile tables.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, hashlib, re, struct, sys
from pathlib import Path
from types import SimpleNamespace
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(tools))
src = ast.parse((tools / 'dmsh_build.py').read_text())
body = [n for n in src.body if (
        isinstance(n, ast.FunctionDef) and n.name in {'gs_slice','spv_single_lane','_ep_drop'} or
        isinstance(n, ast.Assign) and any(isinstance(t, ast.Name) and t.id in {'SG_OPS','SG_BUILTINS'} for t in n.targets))]
if installed:
    from dmsh_abi import _feo_shader
    assert len(body) == 2
exec(compile(ast.Module(body=body,type_ignores=[]),'dmsh_build.py','exec'),globals())

def cross(args, capture_output, text):
    assert args == ['cross','sample.spv','--version','450'] and capture_output and text
    return SimpleNamespace(returncode=status,stdout=glsl)
dmsh_pch = SimpleNamespace(spawn_run=cross)
SPIRV_CROSS = 'cross'
for i in range(256):
    status = 0
    loc, comp = (i*7)%32, 'xyzw'[i%4]
    glsl = f'''layout(triangles) in;
layout(max_vertices = 3, triangle_strip) out;
layout(location = {loc}) in vec4 in_{i}[3];
layout(location = {loc}) out vec4 out_{i};
void main()
{{
    int idx = -1;
    if (false) {{ idx = int(0x80000000); }}
    int v = idx;
'''
    for k in range(3):
        glsl += f'''float p{k} = gl_in[{k}].gl_Position.x;
gl_Position.x = p{k};
float x{k} = in_{i}[v].{comp};
out_{i}.{comp} = x{k};
gl_Layer = floatBitsToInt(x{k});
EmitVertex();
'''
    glsl += '}'
    got = gs_slice('sample.spv')
    assert got == {'loc':loc,'comp':comp}
    print(got['loc'], got['comp'])
    old,new = [('x0);','p0);'), ('triangles','points'), ('EmitVertex();',''), ('gl_Position.x','gl_Position.w'),
               ('EmitVertex();','EndPrimitive();'), ('x0);','invalid);'), ('int idx','float idx'), ('','')][i%8]
    status = int(not old)
    glsl = glsl.replace(old,new,1)
    assert gs_slice('sample.spv') is None
    print('-')

# Synthetic instruction streams cover name padding, masked input pointers,
# all supported operations, partial type declarations and ignored modules.
def op(n,*args): return [(len(args)+1)<<16 | n, *args]
def words(s):
    data = s.encode() + bytes(4-len(s)%4)
    return struct.unpack('<%dI'%(len(data)//4),data)
def encode(x): return struct.pack('<%dI'%len(x),*x)
path = Path('subgroup.spv')
def check(data, expected):
    path.write_bytes(data)
    assert spv_single_lane(path) is expected
    out = path.read_bytes()
    assert (out != data) is expected
    assert not spv_single_lane(path) and path.read_bytes() == out
    print(hashlib.sha256(out).hexdigest())
for i in range(256):
    header = [0x07230203,0x10300,0,256+i,0]
    built = [36,41,4416,4417,4418,4419,4420][i%7]
    mask = built > 41
    start = op(17,1)+op(17,61+i%8)+op(17,4423)+op(17,4431)
    start += op(10,*words('SPV_KHR_shader_ballot'))+op(10,*words('subgroup'))+op(10,*words('keep'))
    start += op(15,0,50,*words('m'*(1+i%17)),20,15,21,19)
    start += op(5,15,*words('removed'))+op(71,15,11,built)+op(71,20,11,0)
    if i&1: start += op(21,3,32,0)
    if i&2: start += op(20,4)
    if i&4: start += op(23,5,3,4)
    start += op(59,6,15,1)+op(54,1,50,0,2)+op(248,51)
    if mask and i&8:
        start += op(65+i%2,6,30,15,8)+op(61,3,31,30)
    start += op(61,5 if mask else 3,32,15)
    for j,n in enumerate((333,334,335,336,337,338,339,345,346,347,348)):
        start += op(n,4,60+j,7,8,9)
    end = op(253)+op(56)
    check(encode(header+start+end), True)
    unsupported = [op(340+i%5,4,85,7,8),op(349+i%18,4,85,7,8),op(65,6,87,15,8,8),
                   op(66,6,88,15,8)+op(65,6,89,88,8)][i%4]
    check(encode(header+start+unsupported+end), False)
    check(encode(header+op(54,1,50,0,2)+op(248,51)+op(0)*(i+1)+end), False)
    if installed:
        for broken in (header+start+[i],header+start+[0xffff0000 | i],header+start+[0x1003d]):
            raw = encode(broken)
            path.write_bytes(raw)
            assert not spv_single_lane(path) and path.read_bytes() == raw
"#;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn geometry_and_single_lane() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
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
            "Incomplete geometry or subgroup trials"
        );
        Ok(out.stdout)
    };
    ensure!(
        run("reference")? == run("installed")?,
        "Geometry or single-lane output changed"
    );
    println!(
        "512 geometry classifications and 768 SPIR-V rewrites or skips matched, 768 malformed streams preserved"
    );
    Ok(())
}
