// SPDX-License-Identifier: MIT
//! Exercise both staged Metal library views with synthetic function tables.
//! No Metal compiler or graphics device is needed.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import hashlib, json, os, shutil, struct, sys
from pathlib import Path

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'
calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1:] == ['pso-libs'], args[1]
        calls += 1
sys.addaudithook(audit)

def sha(data): return hashlib.sha256(data).hexdigest()
def library(seed, names):
    def tag(key, body): return key + struct.pack('<H', len(body)) + body
    def sized(data): return struct.pack('<I', len(data)) + data
    listing = struct.pack('<I', len(names))
    public = private = code = b''
    for i, name in enumerate(names):
        # Fake bitcode bytes, opaque metadata and a third, unspecialized entry.
        blob = bytes([i]) + struct.pack('<I', seed) * (i+1)
        if seed == 3 and i == 0: blob += b'X'*(1<<20)
        body = (tag(b'NAME', name.encode()+b'\0') + tag(b'MDSZ', struct.pack('<Q', len(blob)))
              + tag(b'OFFT', struct.pack('<3Q', len(public), len(private), len(code))) + b'ENDT')
        listing += struct.pack('<I', len(body)+4) + body
        cnst = b'\x01\x00dm_border_off\x00\x35\xd8\x00\x00'
        public += sized((tag(b'CNST', cnst) if i != 2 else b'') + b'ENDT')
        private += sized(tag(b'TEST', bytes([i])) + b'ENDT')
        code += blob
    tail = b'ENDT' + bytes(seed % 9)
    start = 88 + len(listing) + len(tail)
    header = b'MTLB' + bytes(12) + struct.pack('<9Q', start+len(public)+len(private)+len(code),
        88, len(listing)-4, start, len(public), start+len(public), len(private),
        start+len(public)+len(private), len(code))
    return header + listing + tail + public + private + code

def snapshot(folder):
    return [(f.name, os.readlink(f) if f.is_symlink() else '', sha(f.read_bytes()))
            for f in sorted(folder.iterdir()) if f.is_file()]

def trial(i):
    case = Path(f'case {i} λ')
    case.mkdir()
    fast = i % 3 == 0
    image = i % 3 == 1
    p.vol_space.fs_type = lambda path: ('apfs' if fast else ('exfat','smbfs','nfs','msdos')[i%4])
    names = ['main0', 'main_z', 'plain', f'late_{i}_π']
    files = {'vert.metallib':library(i*3, names), 'frag.metallib':library(i*3+1, names),
             'cs.metallib':library(i*3+2, names), 'noise.json':b'ignored', 'bad.metallib':b'malformed'}
    src = case / ('a.img' if image else 'folder')
    if image: p.shader_lib.write(files, str(src))
    else:
        src.mkdir()
        for f, b in files.items(): (src / f).write_bytes(b)
    work = case / 'pair'
    real = work / 'libraries'
    real.mkdir(parents=True)
    (real / 'stale').write_bytes(b'stale')
    bases = [('vert', names[i%4], 'frag', names[(i//4)%4])]
    if i % 2: bases += [('vert', names[3], 'vert', names[1])] + bases
    computes = [('cs', names[(i//7)%4], 'pool_mark_off'), ('bad','main0')]
    if i % 7 == 0: bases = []
    if i % 5 == 0: computes = []
    if i % 11 == 0 and not fast: computes += [('missing','x')]
    lib = src if i%2 else str(src)
    try:
        result = p.real_libraries(lib, bases, work, computes)
        direct = [type(result).__name__, str(result)]
    except FileNotFoundError as error:
        assert computes[-1][0] == 'missing'
        direct = ['missing', str(error)]
    direct.append(snapshot(real))
    p.clear_real_libraries(work)
    assert not real.exists()

    other = case / 'external.metallib'
    other.write_bytes(files['cs.metallib'])
    if not image and i%4 == 2:
        (src / 'sub').mkdir()
        (src / 'frag.metallib').rename(src / 'sub/moved.metallib')
    vert, frag, cs = [sha(files[f+'.metallib']) for f in ('vert','frag','cs')]
    hint = ['vert.metallib', 'frag.metallib', 'absent', '_Path_not_available_X',
            './vert.metallib', 'foo\\vert.metallib', ''][i%7]
    libs = [dict(label=vert, path=hint), dict(label=frag.upper()), dict(label=cs, path=str(other))]
    if i % 4 == 0: libs += [dict(label=vert.upper(), path='vert.metallib')]
    if i % 8 == 0: libs += [dict(label=sha(files['bad.metallib']), path='bad.metallib')]
    if i % 9 == 0: libs += [dict(label='z'), dict(label='A'), dict(label='a')]
    functions, specs = [], []
    for j in range(4 + i%8):
        label = [vert, frag, cs][(j+i)%3]
        name = names[j%4]
        functions.append(dict(name=name, library=('lib:' if j%2 else '') + label, label=str(j)))
        if (i+j)%5: specs.append(dict(function_descriptor=('fnd:' if i%2 else '') + str(j)))
    descriptors = dict(specialized_function_descriptors=specs, library_function_descriptors=functions)
    d = dict(libraries=libs, function_descriptors=descriptors, extra=['π🚀', 1e-12, 2**96, False])
    docs = [d]
    if i%2: docs.append(dict(libraries=list(reversed(libs)), function_descriptors=descriptors))
    if i%11 == 1: docs.append({})
    if i%17 == 2: docs = [{}]
    scripts = []
    for n, doc in enumerate(docs):
        path = case / f'input {n}.mtl4-json'
        path.write_text(json.dumps(doc))
        scripts.append(path)
    real = case / 'prewarm/libraries'
    real.mkdir(parents=True)
    (real / 'stale').write_bytes(b'old')
    try:
        paths = scripts + scripts[:i%2]
        result = p.script_libraries(paths, lib, str(real))
        assert isinstance(result, Path)
        assert result == real
        message = None
    except LookupError as e:
        assert type(e) is LookupError
        message = str(e)
    assert not (real / 'stale').exists()
    print(json.dumps([i, direct, message, snapshot(real), [sha(js.read_bytes()) for js in scripts]]))
    shutil.rmtree(case)

for i in range(224): trial(i)
assert calls == (448 if installed else 0), calls
if installed:
    # Never let a malformed shader name escape the staging folder or let
    # a redirected 'libraries' directory erase the inputs.
    src = Path('inputs')
    src.mkdir()
    (src / 'sentinel').write_bytes(b'keep')
    p.vol_space.fs_type = lambda path: 'nfs'
    work = Path('guard')
    work.mkdir()
    (work / 'libraries').symlink_to(src.resolve())
    for name in ('plain', '../outside'):
        try: p.real_libraries(src, [], work, [(name, 'f')])
        except ValueError: pass
        else: raise AssertionError('accepted unsafe Metal staging path')
        assert (src / 'sentinel').read_bytes() == b'keep'
        if (work / 'libraries').is_symlink(): (work / 'libraries').unlink()
    assert not (work / 'outside.metallib').exists()
"#;

#[test]
#[ignore = "requires the pinned engine and installed Metal library staging"]
fn pso_libs() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let work = tempfile::tempdir()?;
    let compare = |mode| -> Result<String> {
        let result = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode} library staging failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let text = String::from_utf8(result.stdout)?;
        ensure!(
            text.lines().count() == 224,
            "Incomplete {mode} library staging trials"
        );
        Ok(text)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Different library staging in trial {i}");
    }
    println!("224 ordinary and 224 prewarm library staging trials matched");
    Ok(())
}
