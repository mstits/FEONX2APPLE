//! End-to-end, synthetic shared-register vertex shaders. The first Maxwell
//! stage writes R0 and the second consumes it for position.x. Enable an
//! additional SPIR-V validation step with FEONX_SPIRV_VAL=/path/to/spirv-val.
#[path = "../../translator/tests/support/spirv.rs"]
mod spirv;
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROGRAMS: &str = r#"
import ast, hashlib, json, os, random, struct, subprocess, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
installed = sys.argv[2] == 'installed'
if installed:
    sys.path.insert(0,str(tools))
    from dmsh_abi import _feo_shader
src = ast.parse((tools / 'dmsh_build.py').read_text())
f, = (f for f in src.body if isinstance(f,ast.FunctionDef) and f.name == 'vertex_ab')
exec(compile(ast.Module(body=[f],type_ignores=[]),'dmsh_build.py','exec'))

def program(i):
    rng = random.Random(37*i)
    groups = (1+i%16,1+(i//16)%13)
    a = 0x30
    na,nb = (0x50 + n*32 for n in groups)
    b = a+na+(0x30 if i%2 else 0x20)
    code = bytearray(b+nb+(32 if i%2 else 0))
    struct.pack_into('<I', code, 0, 0x12345678)
    for h,stage,n in [(a,0,groups[0]),(b,1,groups[1])]:
        struct.pack_into('<I',code,h,0x61|(stage<<10))
        for j in range(n):
            off = h+0x50+j*32
            # Scheduling word then three unconditional NOPs.
            struct.pack_into('<4Q',code,off,rng.getrandbits(63),*([0x50b0000000070f00]*3))
        struct.pack_into('<Q',code,off+8*(2+i%2),0xe30000000007000f)  # EXIT
        # MOV32I R0, immediate in A. AST position.x, R0 in B.
        bits = 0x3f000000 + (i%8)*0x100000
        mov = (0x010<<52) | (bits<<20) | (7<<16) | 0xf000
        ast_store = (0xeff0<<48) | (255<<39) | (0x70<<20) | (7<<16) | (255<<8)
        struct.pack_into('<Q',code,h+0x50+8,mov if not stage else ast_store)
    ctl = bytearray(0x880)
    struct.pack_into('<I',ctl,0x700,a+na)
    struct.pack_into('<6I',ctl,0x748,a,na,0,b,nb,0)
    return bytes(code),bytes(ctl)

root = Path.cwd()
out = root / 'out'
jobs = []
for i in range(200):
    key = f'{i:016x}'
    path = root / f'{key}.bin'
    merged, c1 = vertex_ab(key,*program(i))
    path.write_bytes(merged[0x30:]) # the translator consumes the SPH first
    jobs.append(dict(key=key,code=str(path),stage='vs',debug=True))
plan = root / 'jobs.json'
plan.write_text(json.dumps(jobs))
subprocess.run([tools/'dmsh_xlate_bin/dmsh_xlate',plan,out],check=True,stdout=subprocess.PIPE,timeout=300)
variants = set()
for i,job in enumerate(jobs):
    key = job['key']
    path = out / (key+'.spv')
    meta = out / (key+'.res.json')
    shader = path.read_bytes()
    assert shader[:4] == bytes.fromhex('03022307')
    print(key,hashlib.sha256(meta.read_bytes()).hexdigest())
    if not installed: continue
    if validator := os.environ.get('FEONX_SPIRV_VAL'):
        subprocess.run([validator,path],check=True,timeout=20)
    msl = subprocess.check_output([tools/'spirv_cross_bin/spirv-cross',path,'--msl','--msl-version','30200'],timeout=30)
    assert f'.gl_Position.x = {0.5+(i%8)/16};'.encode() in msl
    variants.add(msl)
if installed:
    assert len(variants) == 8
    for j,msl in enumerate(sorted(variants)):
        src = root / f'{j}.metal'
        src.write_bytes(msl)
        subprocess.run(['/usr/bin/xcrun','-sdk','macosx','metal','-c',src,'-o',src.with_suffix('.air')],check=True,timeout=90)
"#;

#[test]
#[ignore = "requires setup, the pinned translator and the Metal compiler"]
fn maxwell_vertex_translation() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let run = |mode: &str| -> Result<(tempfile::TempDir, Vec<u8>)> {
        let dir = tempfile::tempdir()?;
        let mut cmd = h.command(dir.path(), PROGRAMS, mode)?;
        if let Some(path) = std::env::var_os("FEONX_SPIRV_VAL") {
            cmd.env("FEONX_SPIRV_VAL", path);
        }
        let out = cmd.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        ensure!(
            out.stdout.iter().filter(|&&b| b == b'\n').count() == 200,
            "Incomplete vertex translations"
        );
        Ok((dir, out.stdout))
    };
    let (old, expected) = run("reference")?;
    let (new, actual) = run("installed")?;
    ensure!(expected == actual, "Vertex reflection changed");
    for i in 0..200 {
        let name = format!("out/{i:016x}.spv");
        let read = |dir: &tempfile::TempDir| std::fs::read(dir.path().join(&name));
        spirv::compare(&read(&old)?, &read(&new)?)?;
    }
    println!(
        "200 synthetic vertex translations matched the pinned SPIR-V and reflection, all eight Metal variants compiled"
    );
    Ok(())
}
