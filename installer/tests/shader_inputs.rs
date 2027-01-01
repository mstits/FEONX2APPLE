//! Use one generated inventory on both paths. A normal installation has
//! different source bytes and therefore must have a different chain ID.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import gzip, json, os, subprocess, sys
from collections import Counter
from pathlib import Path
from types import SimpleNamespace
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_chain as chain
installed = sys.argv[2] == 'installed'
calls = Counter()
if installed:
    bridge = chain._feo_shader
    def trace(stage, action, **fields):
        assert stage == 'chain'
        calls[action] += 1
        return bridge(stage, action, **fields)
    chain._feo_shader = trace

gfx = Path('tree λ/gfx')
xlate = gfx / 'tools/dmsh_xlate'
ryu = gfx.parent / 'third_party/ryujinx'
profile = Path('synthetic profile')
lib = Path('output')
package = Path('build/packs')
for d in (xlate, profile, lib, package): d.mkdir(parents=True)
game = SimpleNamespace(table=lambda name: profile / name)
def write(p, data):
    if data is None:
        p.unlink(missing_ok=True)
        return
    p.parent.mkdir(exist_ok=True, parents=True)
    p.write_bytes(data)

def packed(raw, i):
    pos = i % (len(raw)+1)
    return gzip.compress(raw[:pos], mtime=0) + bytes(i%3) + gzip.compress(raw[pos:], mtime=0) + bytes(i%7)

def probe_inputs(i):
    key = f'{i:016x}'
    game.rows = [('name', ['synthetic']), ('nvn_flag', [key, str(i%5)]), ('nvn', [key]),
                 ('shader_x', ['Ω', '', '😀']), ('nvn_', []), ('nvn_flag', ['tail'])]
    manifest = game.table('pso_manifest.tsv')
    compressed = game.table('pso_manifest.tsv.gz')
    sep = ['\n', '\r', '\r\n', '\x0b', '\x1d', '\u2028', '\x85'][i%7]
    rec = ['ignored', 'G\tone\t', 'G\t\ttwo', 'G a b', 'g\tv\tk', 'M\tother\tkeys']
    if i%4:
        rec += ['G\tz\t😀',f'G\t{key}beyond\tλ{key}\tignored',f'G\t{key}\tλ{key}', 'G\ta\tb', 'G\ta\tb']
    raw = sep.join(rec).encode()
    write(manifest, raw if i%5 else None)
    write(compressed, packed(raw, i) if i%3 else None)
    for j,name in enumerate(chain.INPUT_TABLES):
        if name.startswith('geo_'): continue
        write(game.table(name), bytes([i,j,255,0]) * ((i+j)%6) if (i+j)%3 else None)
    geo = (f'# skip\n  # kept\n{key}   λ{i}\na\x1fb\n\u2002q\tv\n{key}\tλ{i}\tignored\n').encode()
    write(game.table('geo_pairs.tsv'), geo if i%2 else None)
    write(game.table('geo_mesh.tsv'), packed(geo, i) if i%5 else None)
    write(package.with_name('geo_pairs.tsv'), b'local package\n' if i%4 else None)
    before = chain.inputs(game)
    chain.write_stamp(lib, 'Synthetic λ', before)
    assert not (lib/'inputs.tsv.tmp').exists()
    stamp = (lib/'inputs.tsv').read_bytes().hex()
    record = sorted(chain.table_pairs(chain.manifest_path(game), 'G'))
    hand = sorted(chain.asked_mesh_pairs(game))
    allpairs = sorted(chain.mesh_pairs(game, package))
    split = sorted(chain.mesh_pairs(game))
    rows = chain.profile_rows(game).hex()
    # Unrelated rows, compression and repeated geometry records never alter the tag.
    original = packed(raw, i) if compressed.exists() else manifest.read_bytes() if manifest.exists() else b''
    contents = gzip.decompress(original) if compressed.exists() else original
    write(compressed, packed(contents + b'\nV\tother\tinput\n', i))
    assert chain.inputs(game) == before
    return [before, stamp, record, hand, allpairs, split, rows]

def probe_tools(i):
    chain.GFX = str(gfx)
    files = ['tools/dmsh_xlate/Program.cs', '../options.bin', 'tools/dmsh_xlate/dmsh_xlate.csproj']
    chain.FILES = files[i%3:] + files[:i%3] + files[:i%2]
    for j,name in enumerate(files):
        write(gfx/name, bytes([j,i]) * (2**(i%16)))
    os.environ.update(XLATE_DEBUG=str(i%3), XLATE_REDUCED=str(i%2), DMSH_SCONST='λ'+str(i))
    version = chain.version()
    import hashlib
    stamp = xlate / 'inputs.sha256'
    write(stamp, (hashlib.sha256(bytes([i]) * (i+1)).hexdigest() + '\n').encode())
    if not installed:
        # Use the pinned hashing implementation with the new single-file inventory.
        chain.xlate_source_files = lambda gfx: [stamp]
    if i:
        for j,name in enumerate(['A/x.cs', 'A.glsl', 'A-.csproj', '.ignore.cs', 'bin/B.cs', 'a/obj/o.props',
                                 'a/.hide/C.cs', 'A.S', 'Sub/λ.props', 'Sub/β.glsl', 'Sub/β.glsl.bak']):
            write(ryu/name, bytes([j, i]) if (j+i)%5 else None)
    return [version, [str(p) for p in chain.xlate_source_files(gfx)], chain.xlate_source_sha(gfx)]

for i in range(256):
    print(json.dumps([probe_inputs(i), probe_tools(i)], separators=(',',':')))
if installed:
    assert calls == dict(inputs=512, stamp=256, pairs=1024, profile=256, version=256, files=256, xlate=256), calls

# Run the CLI with an isolated interpreter as setup and the Mac driver do.
game.table('game.tsv').write_text('name\tSynthetic\nnvn_value\t1\n')
env = dict(os.environ, DM_GAME=str(profile.resolve()))
out = subprocess.check_output([sys.executable, '-I', '-S', '-B', tools/'dmsh_chain.py', '--inputs'], env=env)
print(out.decode().strip())
"#;

#[test]
#[ignore = "requires pinned and installed shader chain tools"]
fn shader_inputs() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-chain", "dm/gfx/tools/dmsh_chain.py"),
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
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 257 && installed.lines().count() == 257,
        "Incomplete shader input trials"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Shader input trial {i}");
    }
    println!(
        "256 shader and translator inventories, profile inputs, geometry pairs and stamps matched"
    );
    Ok(())
}
