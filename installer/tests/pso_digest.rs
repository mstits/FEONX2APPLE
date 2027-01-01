// SPDX-License-Identifier: MIT
//! Compare the original shader bytes, sorted name table, aggregate archive
//! identity and cached subset lookups without invoking a Metal compiler.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, shutil, sys
from pathlib import Path

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'

calls, active = 0, False
def audit(event, args):
    global calls
    if not active: return
    if installed and event == 'open' and isinstance(args[0], str):
        assert not args[0].lower().endswith(('.img', '.metallib')), args[0]
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1:] == ['pso-digest'], args[1]
        calls += 1
sys.addaudithook(audit)

def invoke(operation, *args):
    global active
    before, active = calls, True
    try: return operation(*args)
    finally:
        active = False
        assert calls == before + int(installed), (operation.__name__, before, calls)

class Digests(dict):
    def __getitem__(self, name):
        seen.append(name)
        return super().__getitem__(name)
    def items(self): raise AssertionError('the batch requested the whole digest table')

def error(fn, *args):
    try: invoke(fn, *args)
    except (KeyError, OSError) as e: return [type(e).__name__, str(e)]
    raise AssertionError('expected a digest lookup error')

def trial(i):
    case = Path(f'case {i} λ')
    case.mkdir()
    src = case / 'shader files'
    src.mkdir()
    image = case / ('Metal.IMG' if i%5 == 0 else 'Metal.img')
    # A stem can be a prefix of another. Appending .metallib before sorting
    # changes their order. Preserve composed Unicode and non-ASCII names.
    stem = f'v{i}'
    names = [stem, stem+'-', stem+'_bp', 'π🚀', 'frame 2', 'f.b', 'É', 'quote"tab\t']
    names += [f'cs{j*7}_{i}' for j in range(i%13)]
    names = names[:1+i%len(names)] if i%4 else names
    files = {}
    for j, name in enumerate(names):
        n = (i*29 + j*7) % 303
        if j == 0 and i%17 == 0: n = (1<<20) + (i//17)%3 - 1
        if j == 1 and i%5 == 0: n = 0
        data = bytes([(i+j)%256, j, 255, 0]) * (n//4) + bytes(n%4)
        files[name+'.metallib'] = data
    files['unused.metallib'] = b'not consumed'
    files['noise.json'] = b'other metadata'
    aliases = {}
    if i%4 == 0:
        a, b = [name+'.metallib' for name in names[:2]]
        files[b] = files[a]
        aliases = {a:1, b:1}
    for name, data in files.items():
        if aliases and name == b: (src/name).symlink_to(a)
        else: (src/name).write_bytes(data)
    p.shader_lib.write(files, str(image), share=aliases)
    direct, combined = (src, image) if i%2 else (image, src)
    if i%3: direct = str(direct)
    order = names[i%len(names):] + names[:i%len(names)]
    pairs = [(name, 'v', order[j-1], 'f') for j, name in enumerate(order)]
    kernels = [(name, 'c', 'pool_mark_off') if j%2 else (name, 'c') for j, name in enumerate(reversed(order))]
    if i%7 == 0: pairs = []
    if i%11 == 0: kernels = []
    if i == 223: pairs *= 1024
    pairs += pairs[:3]
    kernels += kernels[-2:]
    table = invoke(p._library_digests, direct, pairs, kernels)
    expected = sorted({x for v, _, f, _ in pairs for x in (v,f)} | {k[0] for k in kernels})
    assert type(table) is dict and list(table) == expected
    assert all(type(v) is bytes and len(v)==32 for v in table.values())
    digest = invoke(p.library_digest, combined, pairs[::-1], kernels[::-1])
    assert len(digest) == 64 and digest == digest.lower()
    cached = Digests(table)
    cached['unused'] = b'ignored'
    sub = pairs[::3], kernels[1::2]
    if expected and i%6 == 0: cached[expected[0]] = bytes(i%37)
    if i == 222:
        sub = [], [(f'cached{j}', 'main') for j in reversed(range(8213))]
        cached.update({name: j.to_bytes(4, 'little') for j, (name, _) in enumerate(sub[1])})
    seen.clear()
    subset = invoke(p.library_digest, case/'absent', *sub, cached)
    assert seen == sorted({x for v, _, f, _ in sub[0] for x in (v,f)} | {k[0] for k in sub[1]})
    failures = []
    if i%13 == 0:
        # Report the earliest missing stem even across worker boundaries.
        missing = [('z_missing', '', 'a_missing', '')] + pairs
        for lib in (src, image):
            failures.append(error(p._library_digests, lib, missing, kernels))
        failures.append(error(p.library_digest, src, missing, kernels, cached))
    if i%17 == 0:
        (src/'dir.metallib').mkdir()
        failures.append(error(p.library_digest, src, [], [('dir', 'ignored')]))
    print(json.dumps([i, [(k,v.hex()) for k,v in table.items()], digest, subset, failures]))
    shutil.rmtree(case)

seen = []
for i in range(224): trial(i)
bad = Path('bad.img')
bad.write_bytes(b'DMROMFS1')
assert invoke(p._library_digests, bad, []) == {}
try: invoke(p._library_digests, bad, [], [('shader','entry')])
except ValueError: pass
else: raise AssertionError('accepted a truncated image')
"#;

#[test]
#[ignore = "requires the pinned engine and installed Metal digest reader"]
fn pso_digest() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode} Metal digest checks failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let text = String::from_utf8(result.stdout)?;
        ensure!(
            text.lines().count() == 224,
            "Incomplete {mode} Metal digest trials"
        );
        Ok(text)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(expected, actual, "Metal digest differs in trial {i}");
    }
    println!("224 loose, 224 packed and 224 cached Metal digest trials matched");
    Ok(())
}
