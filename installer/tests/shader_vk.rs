//! Compare installed Vulkan normalization with the pinned implementation.
//! Decode raw bytes, preserve debug names on non-functions and check the
//! material path, including all direct-load and type reuse combinations.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import sys, struct, hashlib, random
from pathlib import Path
tools = Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0, str(tools))
import vk_shaders as vk
installed = sys.argv[2] == 'installed'
assert Path(vk.__file__).samefile(tools/'vk_shaders.py')
def op(code, *args): return [((len(args)+1)<<16) | code, *args]
def encode(words): return struct.pack(f'<{len(words)}I', *words)
def text(b):
    buf = b + bytes(4 - len(b)%4)
    return struct.unpack(f'<{len(buf)//4}I', buf)
def digest(words): return hashlib.sha256(encode(words)).hexdigest()
def process(words, path):
    try: return digest(vk.shader_words(('test', path, encode(words))))
    except SystemExit as e: return str(e)
rng = random.Random(3571)
for i in range(640):
    model = 4 if i%17 == 1 else 0
    entry = op(15, model, 30, *text(b'main'), 7, 8)
    if i%29 == 3: entry += op(15, 0, 31, *text(b'other'), 7)
    material = 'unit.material.bin@0x20'
    header = [vk.MAGIC, 0x10000, 0, 300+i, 0]
    flags = op(5, 7, *text([b'a_indices', b'a_texcoord4', b'x_indices'][i%3]))
    if i%4: flags += op(5, 30, *text(b'helper'))
    flags += op(5, 8, *text(b'a_indices2')) + op(71, 7, 30, i%8)
    arrays = op(30, 20, 22, 21) + op(28, 21, 1, 25) + op(29, 22, 1)
    if i%3: flags += op(71, 21, 6, 32)
    flags += op(72, 20, 1, 6, 16) + op(72, 20, 0, 6, i+1)
    if i%2: flags += op(5, 31, *text(b'last'))
    flags += op(72, 20, i%4, 6, i+3)
    types = op(21, 1, 32, 1) + op(32, 2, 1, 1) + op(59, 2, 7, 1) + op(59, 2, 8, 1)
    if i%5: types += op(21, 3, 32, 0)
    if i%5 in (1, 4): types += op(32, 4, 1, 3)
    code = op(54, 95, 30, 0, 99) + op(8, 6, 7, 1)
    for j in range(rng.randrange(12)): code += op(61, 1, 40+j, rng.choice((7,8)))
    if i%11 == 0: code += op(83, 2, 88, 7)
    code += op(56) + op(54, 95, 31, 0, 99) + op(56)
    words = header+entry+flags+types+arrays+code
    raw = encode(words)
    pad = bytes(i%23)
    src = pad+raw+pad
    assert vk.whole_module(src,len(pad),len(pad)+len(raw))
    assert not vk.whole_module(src,len(pad),len(pad)+len(raw)-4*2)
    assert not vk.whole_module(raw+bytes(4),0,len(raw)+4)
    assert not vk.whole_module(raw,0,len(raw)+1)
    assert not vk.whole_module(raw[:-2],0,len(raw)-2)
    normal = process(words, 'unit.spv')
    assert normal == digest(vk.strip_fn_names(vk.fix_strides(words)))
    assert process(words+[0], 'unit.spv') == '[RED] SPIR-V instruction length 0'
    print(i, normal, process(words, material))
if installed:
    for bad in (header+[0xffff0001], header+op(15, 0, 1, 0xffffffff),
                header+op(15, 4, 1, 0xffffffff), header+op(15, 0), header+op(28),
                header+op(15, 0, 1, 0)+op(15, 4, 2, 0xffffffff)):
        assert process(bad, material)=='[RED] Truncated SPIR-V module'
"#;

#[test]
#[ignore = "requires pinned and installed Vulkan shader tools"]
fn vulkan_modules() -> Result<()> {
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
        ensure!(rows.lines().count() == 640, "Missing test rows");
        Ok(rows)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b);
    }
    println!("640 Vulkan modules matched on both ordinary and material paths");
    Ok(())
}

// Use both functions in a single interpreter. Alternate order and compare
// results outside the timed interval. The module size varies each round.
const BENCH: &str = r#"
import sys, struct, time, statistics, importlib.util
from pathlib import Path
sys.path.insert(0, str(Path(sys.argv[1])/'dm/gfx/tools'))
import vk_shaders
spec = importlib.util.spec_from_file_location('pinned_vk', sys.argv[3])
pinned = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pinned)
def op(code, *args): return [((len(args)+1)<<16)|code, *args]
def trial(i):
    words = [0x07230203, 0x10000, 0, 10000, 0] + op(15,0,30,0,7)
    words += op(5,7,0x6e695f61,0x65636964,0x73) + op(5,30,0x00727261)
    words += op(71,7,30,1) + op(72,20,0,6,16) + op(29,21,1) + op(30,20,21)
    words += op(21,1,32,1) + op(32,2,1,1) + op(59,2,7,1) + op(54,96,30,0,98)
    words += op(61,1,31,7)
    for j in range(256+(i*407)%1801): words += op(128,1,32+j,31+j,31)
    words += op(56)
    return i, ('x.material.bin@0' if i&1 else 'x.spv'), struct.pack(f'<{len(words)}I',*words)
for flags in (0,1):
    times = [[],[]]
    impl = [pinned.shader_words,vk_shaders.shader_words]
    for i in range(-16,224):
        src = trial(2*i+flags)
        result = [None,None]
        for index in [i&1,1-(i&1)]:
            start = time.perf_counter_ns()
            result[index] = impl[index](src)
            elapsed = time.perf_counter_ns()-start
            if i>=0: times[index].append(elapsed)
        assert result[0] == result[1]
    p,r = [statistics.median(t)/1000 for t in times]
    print(f"{'material' if flags else 'ordinary'} 224 pairs, median Python {p:.2f} us, Rust {r:.2f} us, {p/r:.2f}x")
"#;

#[test]
#[ignore = "requires pinned and installed Vulkan shader tools"]
fn measure_vulkan_modules() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-vk", "dm/gfx/tools/vk_shaders.py"),
    ])?;
    let d = tempfile::tempdir()?;
    let worker = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine/dm/gfx/tools/vk_shaders.py");
    let output = h
        .command(d.path(), BENCH, "installed")?
        .arg(worker)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    print!("{}", String::from_utf8(output.stdout)?);
    Ok(())
}
