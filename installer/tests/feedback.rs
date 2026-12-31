//! Compare transformed Metal source and feedback layouts without a game.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, contextlib, hashlib, io, json, random, re, struct, subprocess, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_ampere
installed = sys.argv[2] == 'installed'
if installed:
    import dmsh_abi
    dispatch = dmsh_abi._feo_shader.feedback
    calls = {'layout': 0, 'capture': 0}
    def observe(data,tf=None,geometry=False):
        calls['layout' if tf is None else 'capture'] += 1
        return dispatch(data,tf,geometry)
    dmsh_abi._feo_shader.feedback = observe
TF_SLOT = 8
for node in ast.parse((tools/'dmsh_build.py').read_text()).body:
    if isinstance(node,ast.FunctionDef) and node.name in ('tf_layout', 'vs_tf'):
        exec(compile(ast.Module([node],[]),'dmsh_build.py','exec'))

def source(i):
    params = ['constant uint& mask [[buffer(0)]]']
    if i&1: params.append(f'uint vid{i} [[vertex_id]]')
    if i&2: params.append(f'uint iid{i} [[instance_id]]')
    return '''#include <metal_stdlib>
using namespace metal;
struct main0_out {
    float4 attr0 [[user(locn0)]];
    float4 attr2 [[user(locn2)]];
    float4 pos [[position]];
};
vertex main0_out main0(''' + ',\n    '.join(params) + ''') {
    main0_out out = {};
    out.pos = float4(0, 0, 0, 1);
    if (mask > 0) { return out; }
    out.attr0.x = 1;
    return out;
}
'''
digest=hashlib.sha256()
def record(value):
    digest.update(json.dumps(value, sort_keys=True).encode())
rng=random.Random(971)
for i in range(256):
    control=bytearray(0x880)
    assert tf_layout('disabled', control) is None
    first = i%4
    for b in range(first,4):
        if b!=first and rng.randrange(2): continue
        n = 128 if i==255 else 1+rng.randrange(12)
        locations = bytes([32]+[rng.randrange(32,64) for _ in range(n-1)])
        widths = bytes([1+rng.randrange(4) for _ in range(n)])
        control[0x6e8+b] = n
        struct.pack_into('<H',control,0x6dc+2*b,4*sum(widths))
        p=0xdc+128*b
        control[p:p+n] = locations
        control[p+0x400:p+0x400+n] = widths
    layout = tf_layout('test',control)
    assert len(layout)==4 and layout[first]['stride'] > 0
    src=source(i)
    emitted=vs_tf(src, layout, bool(i&4))
    record([layout,emitted])
    if installed and i<8:
        path=Path(f'feedback-{i}.metal')
        path.write_text(src+emitted)
        subprocess.run(['xcrun','-sdk','macosx','metal','-c','-fmodules-cache-path=modules',str(path),'-o',f'feedback-{i}.air'],check=True)
    pos=0xdc+first*128
    offset, value = [(0x6e8+first,0),(0x6e8+first,255),(pos,31),(pos,64),
                     (pos+0x400,0),(pos+0x400,5),(0x6dc+2*first,1),(0x6dd+2*first,255)][(i//4)%8]
    control[offset]=value
    output=io.StringIO()
    with contextlib.redirect_stdout(output):
        assert tf_layout(str(i),memoryview(control)) is None
    record(output.getvalue())
    # NVN2 scalar mode allows an arbitrary component order.
    ampere=bytearray(0xe8)
    ampere[0x54],ampere[0xa7]=1,1
    struct.pack_into('<II',ampere,0xc4,0xd8,0xe6)
    struct.pack_into('<IHBB',ampere,0xd8,1,8,0,2)
    ampere[0xe0:0xe6]=bytes([0x20+i%128,0x20+(127-i%128),0,0,1,1])
    record(vs_tf(src,dmsh_ampere.transform_feedback(ampere),bool(i&1)))
try: vs_tf('fragment void missing() {}',layout)
except SystemExit as e: record(str(e))
else: raise AssertionError('accepted absent vertex entry')
if installed: assert calls == {'layout':512, 'capture':513}, calls
print(digest.hexdigest())
"#;

#[test]
#[ignore = "requires the pinned shader tools, setup and Apple Metal compiler"]
fn feedback() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let run = |mode: &str| -> Result<Vec<u8>> {
        let dir = tempfile::tempdir()?;
        let out = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(out.stdout)
    };
    ensure!(
        run("reference")? == run("installed")?,
        "Transform feedback layouts or generated Metal source changed"
    );
    println!(
        "256 each of disabled, active, malformed and NVN2 scalar cases matched and eight Mac capture shaders compiled"
    );
    Ok(())
}
