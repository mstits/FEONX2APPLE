//! Compare entry selection, geometry proofs, instance routing, input aliases
//! and Metal source edits against the pinned tool without a driver or GPU.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import hashlib, random, struct, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import vk_shaders as vk
assert Path(vk.__file__).samefile(tools / 'vk_shaders.py')

def op(code, *args):
    return [((len(args)+1) << 16) | code, *args]

def name(raw):
    raw += bytes(4-len(raw)%4)
    return struct.unpack(f'<{len(raw)//4}I', raw)

def header(i):
    return [vk.MAGIC, 0x10000, i, 1000+i, 0]

def digest(words):
    return hashlib.sha256(struct.pack(f'<{len(words)}I', *words)).hexdigest()

def geometry(i):
    # A position, a user varying, and two uint inputs eligible for routing.
    # Some programs emit straight-line copies and others use a bounded loop.
    case = i % 32
    loop = (i // 32) % 2
    loc = (13*i + i//32) % 32
    iface = [50, 51, 52, 53, 60, 61, 62]
    if case == 10: iface.pop()
    words = header(i) + op(17, 1) + op(17, 2) + op(17, 57) + op(14, 0, 1)
    words += op(15, 3, 90, *name(f'geometry{i}'.encode()), *iface)
    words += op(16, 90, 22) + op(16, 90, 29) + op(16, 90, 26, 4 if case == 8 else 3)
    if i % 3: words += op(16, 90, 0, 1)
    if case == 9: words += op(16, 90, 0, 2)
    if case == 11: words += op(10, 0)
    if case == 12: words += op(17, 99)
    if case == 13: words += op(331, 90, 22)
    if case == 14: words += op(332, 50, 30, 27)
    words += op(71, 50, 11, 0) + op(71, 51, 30, 32 if case == 15 else loc)
    words += op(71, 52, 30, (loc+1)%32) + op(71, 53, 30, 42)
    words += op(71, 60, 11, 0) + op(71, 61, 11, 10) + op(71, 62, 30, 42)
    if case == 16: words += op(71, 60, 11, 0)
    words += op(21, 10, 32, 0) + op(21, 11, 32, 1) + op(22, 12, 32) + op(23, 13, 12, 4)
    for n in range(4): words += op(43, 11, 20+n, n)
    words += op(43, 11, 24, 0xffffffff)
    words += op(28, 30, 13, 23) + op(28, 31, 10, 22 if case == 17 else 23)
    words += op(32, 40, 1, 30) + op(32, 41, 1, 31) + op(32, 42, 3, 13) + op(32, 43, 3, 10)
    words += op(59, 40, 50, 1) + op(59, 41, 51, 1) + op(59, 41, 52, 1) + op(59, 40, 53, 1)
    words += op(59, 42, 60, 3) + op(59, 42 if case == 18 else 43, 61, 3) + op(59, 42, 62, 3)
    words += op(54, 7, 90, 0, 8) + op(248, 100) + op(59, 44, 75, 7)
    if case == 19: words += op(249, 100)  # endless branch must exhaust the proof budget
    if case == 20: words += op(249, 998)
    if case == 21: words += op(250, 20, 100, 100)
    if case == 22: words += op(200)
    if loop:
        words += op(249, 101) + op(248, 101)
        # Parallel phis. The second reads the previous first value.
        words += op(245, 11, 110, 20, 100, 111, 102) + op(245, 11, 112, 24, 100, 110, 102)
        words += op(128, 11, 113, 112, 21) + op(177, 9, 114, 110, 23)
        words += op(246, 103, 102, 0) + op(250, 114, 102, 103) + op(248, 102)
    for n in range(1 if loop else 3):
        index = 113 if loop else 20+n
        base = 200+20*n
        words += op(65, 45, base, 50, 20 if case == 23 else index)
        words += op(65, 46, base+1, 52 if case == 24 and n else 51, index)
        words += op(65, 45, base+2, 53, 23 if case == 25 and not loop else index)
        words += op(61, 13, base+3, base) + op(61, 10, base+4, base+1)
        words += op(61, 13, base+5, base+2)
        if case == 0 or case == 25 and loop:
            # Only a load through the symbolic index defeats this proof.
            words += op(65, 46, base+15, 51, base+4)
            if case == 25: words += op(61, 10, base+16, base+15)
        # Copy through a composite, a local variable and a derived pointer.
        words += op(80, 14, base+6, base+3, base+4, base+5) + op(62, 75, base+6)
        words += op(65, 46, base+7, 75, 21) + op(61, 10, base+8, base+7)
        words += op(81, 13, base+9, base+6, 2) + op(83, 13, base+10, base+3)
        if case != 26 or n == 0: words += op(62, 60, base+10)
        words += op(62, 61, 20 if case == 27 else base+8)
        words += op(62, 62, base+3 if case == 28 else base+9)
        if case == 29: words += op(62, 50, base+3)
        words += op(218)
        if case == 30: words += op(218)
    if loop:
        words += op(128, 11, 111, 110, 21) + op(249, 101) + op(248, 103)
    if i % 2: words += op(219)
    if case == 31: words += op(219) + op(219)
    words += op(253) + op(56)
    result = vk.geometry_viewport(words)
    expected = case < 8 or (case == 24 or case == 26) and loop
    assert result == (loc if expected else None), (i, result)
    return result

def vertex(i):
    # Input components can disambiguate two locations. The index output must
    # be written only by direct loads, with no derived pointers or aliases.
    case = i % 19
    loc = (i * 7) % 29
    words = header(i) + op(14, int(case==1), 1) + op(15, 0, 80, *name(b'v'), 1, 2, 3, 4)
    words += op(71, 1, 11, 42 if case == 2 else 43) + op(59, 11, 1, 1)
    words += op(59, 11, 2, 1) + op(71, 2, 30, loc) + op(71, 2, 31, i%3)
    words += op(59, 11, 5, 1) + op(71, 5, 30, loc+int(i%5==0))
    if i%2: words += op(71, 5, 31, i%3)
    words += op(59, 12, 3, 3) + op(59, 12, 4, 3)
    words += op(71, 3, 30, loc+1) + op(71, 4, 30, loc+int(case==3))
    words += op(54, 7, 80, 0, 8) + op(61, 10, 30, 1) + op(61, 10, 31, 1)
    if case != 4: words += op(62, 3, 30)
    words += op(62, 4, 31)
    if case == 5: words += op(62, 3, 99)
    if case in (6, 7, 8): words += op([65, 66, 83][case-6], 9, 90, 3)
    if case in (9,10): words += op(63+case-9, 3, 4)
    if case in (11,12,13): words += op([10, 67, 70][case-11], 9, 90, 3)
    if case in (14,15): words += op(17, 4441+case-14)
    if case == 16: words += op(54, 7, 81, 0, 8)
    if case == 17: words += op(71, 4, 30, loc)
    if case == 18: words += op(62, 4, 30)
    words += op(253) + op(56)
    result = vk.instance_locations(words)
    duplicate = vk.has_duplicate_input_locations(words)
    assert type(duplicate) is bool and duplicate == (i%5 != 0 and (i%2 == 1 or i%3 == 0))
    assert type(result) is list and result == sorted(set(result))
    return result, duplicate

def entries(i):
    rng = random.Random(i+327)
    names = [b'', b'\xffA', b'main', b'main', f'vs{i}'.encode()]
    words = header(i)
    for j, text in enumerate(names):
        fn = 60+j
        words += op(15, j % 3, fn, *name(text), 11, 12+i)
        words += op(16, fn, 26, (i+j)%32+1) + op(331, fn, 19, 40)
        for mode in rng.sample([1,2,3,4,5,22,24], rng.randrange(8)): words += op(16, fn, mode)
        words += op(5, fn, *name(text))
    ops = list(vk.spv_ops(words))
    assert all(type(row) is tuple and type(row[1]) is tuple for row in ops)
    assert all(vk.entry_interface(a) == (11,12+i) for code,a in ops if code == 15)
    assert vk.entry_interface([0, 1, *name(b'four'), 2]) == [2]
    entries = vk.shader_entries(words)
    assert entries == [(j%3, 60+j, text) for j,text in enumerate(names)]
    chosen = entries[i%len(entries)]
    kept = vk.only_entry(words, chosen)
    assert vk.shader_entries(kept) == [chosen]
    assert all(args[0] == chosen[1] for code,args in vk.spv_ops(kept) if code in (16,331))
    return digest(kept), vk.tess_control_mode(words, chosen[1])

def variant(i):
    key = f'{i:016x}_0'
    loc = i % 31
    ty = 'int' if i%9==1 else 'uint'
    attr = 'point_size' if i%9 == 2 else 'position'
    src = f'// \u03b1\nstruct vk_{key}_out \n{{float4 p [[{attr}]];\n'
    src += f'    {ty} index_{i} [[user(locn{loc})]];\n}};\n'
    src += f'vk_{key}_out vk_{key}(uint arg [[buffer({i})]],\n uint id) {{ }}'
    m = vk.entry_args(src, key, 'unit')
    assert m.group(1) == src[m.start(1):m.end(1)]
    result = vk.viewport_variant(src, key if i%9 != 3 else key+'_x', loc+int(i%9==4))
    assert (result is None) == (i%9 in [1,2,3,4])
    return None if result is None else hashlib.sha256(result.encode()).hexdigest()

def failure(fn, *args):
    try: fn(*args)
    except (SystemExit, ValueError, IndexError, KeyError, StopIteration) as exc:
        return type(exc).__name__, str(exc)
    raise AssertionError(fn)

for i in range(384):
    words = header(i) + op(54, 10, 50)
    broken = words + [0 if i%2 else (i+2)<<16 | 15]
    it = vk.spv_ops(broken)
    assert next(it) == (54, (10,50))
    bad = failure(next, it)
    assert bad == ('SystemExit', '[RED] malformed SPIR-V instruction length')
    errors = [failure(vk.entry_args, 'void f(){}', str(i), 'unit'),
              failure(vk.entry_interface, (0, 1, 0xffffffff)),
              failure(vk.tess_control_mode, header(i)+op(16, i, 26, 2, 3), i),
              failure(vk.shader_entries, broken)]
    print(i, geometry(i), vertex(i), entries(i), variant(i), errors)
"#;

#[test]
#[ignore = "requires pinned and installed Vulkan shader tools"]
fn vulkan_viewport() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-vk", "dm/gfx/tools/vk_shaders.py"),
    ])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = h.command(work.path(), CASES, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows = String::from_utf8(output.stdout)?;
        ensure!(rows.lines().count() == 384, "Missing viewport trials");
        Ok(rows)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b);
    }
    println!("384 Vulkan viewport, input, entry and tessellation trials matched");
    Ok(())
}
