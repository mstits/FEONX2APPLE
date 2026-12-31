//! Compare the Metal image atomic pass against the pinned translator.
mod support;
use anyhow::{Result, ensure};
use std::process::Command;
use support::Harness;

const TRIALS: &str = r#"
import json, sys
from pathlib import Path

root = Path(sys.argv[1])
tools = root / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_atomic as a
assert Path(a.__file__) == tools / 'dmsh_atomic.py'

def outcome(fn, src):
    try: return ['ok', fn(src)]
    except ValueError as e: return ['error', str(e)]

for i in range(256):
    name = f'image_{i}_rg32ui'
    kind = ['texture2d', 'texture3d', 'texture2d_array'][i % 3]
    ty = f'{kind}<uint, access::read_write>'
    if i & 1: ty = f'array<{ty}, 12>'
    decl = f'{ty} {name} [[id({i})]];'
    target = ('s.group.' if i & 2 else '') + name
    if i & 1: target += '[id + 1]'
    coord = ['uint2(x, y)', 'uint3(x, f(y, 1), z)', 'uint2(y, x), layer'][i % 3]
    op = 'max' if i & 4 else 'min'
    indent = '\t' if i & 8 else '    '
    def stmt(word, flags):
        prefix = f'uint _{i} = ' if i & flags else ''
        suffix = '.x;  ' if i & (flags << 1) else ';'
        return f'{indent}{prefix}{target}.atomic_fetch_{op}({coord}, {word}){suffix}'
    low = stmt(f'lo[{i}]', 16)
    high = stmt(f'f({i}, v[j + 1])', 64)
    query = ['width', 'height', 'depth', 'array_size'][i % 4]
    head = f'{decl}\nuint n = {target}.get_{query}();\n'
    src = head + low + '\n' + high + ('\n' if i & 1 else '')
    other = src.replace(name, 'other_' + name)
    paired = a.check_msl(src)
    assert '<ulong,' in paired and f'.atomic_{op}(' in paired
    assert a.wide_atomics(src) == paired and a.check_msl(paired) == paired
    assert a.check_msl('float4 plain;') == 'float4 plain;'
    native = f'tex.atomic_fetch_add(uint2(x, y), {i});'
    assert a.check_msl(native) == native
    untouched = head + f'{target}.read({coord});'
    assert a.check_msl(untouched) == untouched
    guard = [f'device atomic_uint * img{i}_atomic;', f'device\natomic_int* p{i}_atomic [[id(1)]];',
             'spvImage2DAtomicCoord(tc, tex)'][i % 3]
    assert a.wide_atomics(guard) == guard
    bad = [
        head + low,
        head + low + '\n' + high.replace(coord, f'coord_{i}'),
        head + low + '\n' + high.replace(op, 'min' if op == 'max' else 'max'),
        head + low + '\n' + high.replace(target, 'foreign.' + target),
        src + f'\n{target}.read(pos);',
        src + f'\n{target}.atomic_fetch_add(pos, 0);',
        guard,
    ]
    errors = [outcome(a.check_msl, text) for text in bad]
    assert all(row[0] == 'error' for row in errors), (i, errors)
    multi = a.check_msl(src + '\n' + other)
    assert multi.count('<ulong,') == 2
    args = a._split_args(f' x, f(x, y), z[{i}, t], g(w[{i}], 2) ')
    print(json.dumps([i, paired, multi, args, errors]))

if sys.argv[2] == 'installed':
    kernels = ['#include <metal_stdlib>', 'using namespace metal;']
    for op in ['min', 'max']:
        kernels.append(a.check_msl(f'''kernel void combine_{op}(
    texture2d<uint, access::read_write> image_rg32ui [[texture(0)]],
    uint2 p [[thread_position_in_grid]]) {{
    if (p.x < image_rg32ui.get_width() && p.y < image_rg32ui.get_height()) {{
        image_rg32ui.atomic_fetch_{op}(p, p.x);
        image_rg32ui.atomic_fetch_{op}(p, p.y);
    }}
}}'''))
    Path('atomics.metal').write_text('\n'.join(kernels))
"#;

fn probe(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} image atomic trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    if mode == "installed" {
        let compiled = Command::new("xcrun")
            .current_dir(work.path())
            .args([
                "-sdk",
                "macosx",
                "metal",
                "-std=metal3.2",
                "-mmacosx-version-min=26.6",
                "-c",
                "atomics.metal",
                "-o",
                "atomics.air",
            ])
            .output()?;
        ensure!(
            compiled.status.success() && work.path().join("atomics.air").metadata()?.len() > 0,
            "Native image atomic kernels failed to compile: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
    }
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine, the installed Mac shader tools and the Metal compiler"]
fn shader_atomic() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-atomic", "dm/gfx/tools/dmsh_atomic.py"),
    ])?;
    let reference = probe(&harness, "reference")?;
    let installed = probe(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete image atomic comparison"
    );
    for (i, (pin, mac)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(pin, mac, "Image atomic mismatch at case {i}");
    }
    println!("256 native image atomic translations and 1,792 refusal diagnostics matched");
    Ok(())
}
