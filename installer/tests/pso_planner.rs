//! Compare Metal pipeline choices and serialized compiler inputs without invoking metal-tt.
mod support;
use anyhow::{Result, ensure};
use std::path::Path;
use support::Harness;

// Use the public Python API on both sides. A generated MTLB needs only the
// name and public constant tables for this test. No compiled shaders are used.
const TRIALS: &str = r#"
import collections, hashlib, json, os, struct, sys
from pathlib import Path

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'
calls = collections.Counter()
current = None
def operation(action, fn, *args):
    global current
    current = action
    try: return fn(*args)
    finally: current = None
def audit(event, args):
    if event == 'subprocess.Popen' and current == 'direct':
        assert args[1][1:2] == ['pso-planner'], args[1][:2]
    if event == 'subprocess.Popen' and args[1][1:2] == ['pso-planner']:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls[current] += 1
sys.addaudithook(audit)

def library(entries):
    def tag(name, value):
        return name + struct.pack('<H', len(value)) + value
    names = struct.pack('<I', len(entries))
    meta = b''
    for entry, constants in entries:
        data = tag(b'NAME', entry.encode() + b'\0') + b'ENDT'
        names += struct.pack('<I', len(data)+4) + data
        items = struct.pack('<H', len(constants))
        for index, name in enumerate(constants):
            items += name.encode() + b'\0' + struct.pack('<BHB', 53, index, 0)
        data = (tag(b'CNST', items) if constants else b'') + b'ENDT'
        meta += struct.pack('<I', len(data)) + data
    header = bytearray(0x58)
    header[:4] = b'MTLB'
    struct.pack_into('<4Q', header, 24, len(header), len(names), len(header)+len(names), len(meta))
    return bytes(header) + names + meta

def trial(i):
    chain = f'{i:012x}'
    tree = Path.cwd() / (f'case {i}' + (' \u03c0\U0001f680' if i % 8 < 2 else ''))
    tree.mkdir(exist_ok=True)
    files = {}
    def shader(name, entries, **data):
        files[f'{name}_b.json'] = json.dumps(dict({'chain':chain}, **data)).encode()
        if entries is not None:
            suffix = '_bp' if isinstance(data.get('pull'), dict) else '_b'
            files[name + suffix + '.metallib'] = library(entries)

    v, f, c = f'vertex{i}', f'pixel{i}', f'compute{i}'
    vc = ('dm_sparse_off', 'dm_border_off') if i & 2 else ()
    pc = ('dm_rop_fc', 'dm_bz_fc', 'dm_gmem_wide') if i & 4 else ()
    cc = ('dm_pool_mark_off', 'dm_sparse_off', 'dm_sb_fits', 'dm_mwa3_fc')
    pull = ({'pull':{'entry':'pull', 'entry_z':'pullZ'}, 'vertex_inputs':[1]} if i & 8 else {})
    shader(v, [('v',vc), ('vz',vc), ('pull',vc), ('pullZ',vc)], entry='v', entry_z='vz', **pull)
    shader(f, [('main0',pc), ('early', ('other',) if i & 16 else pc)], entry_early='early')
    entry = 'cs_\u4e2d_\U0001f680' if i % 8 < 2 else 'cs'
    shader(c, [('stub',()), (entry,cc)], stage='cs', entry=entry)
    shader('basic', [('main0', ())], entry='main0')
    shader('old', [], chain='missing')
    shader('mesh', [], mesh_stage=True)
    shader('attrs', [], vertex_inputs=[1])
    shader('layer', [], layer_out=True)
    shader('primitive', [], raster={'primitive_id': True})
    shader('absent', None, entry='v')
    shader('unknown', [('main0', ('unbound',))], entry='main0')
    shader('bad_entry', [('unused',())], entry='missing')
    shader('wrong_stage', [('main0', ())], stage='vs')
    files['truncated_b.metallib'] = files[f'{c}_b.metallib'][:-1]
    files['truncated_b.json'] = files[f'{c}_b.json']
    files['invalid_b.json'] = b'not json'

    directory = tree / ('b-' + chain)
    if i % 2:
        directory = directory.with_suffix('.img')
        p.shader_lib.write(files, str(directory))
    else:
        directory.mkdir(exist_ok=True)
        for name, data in files.items(): (directory / name).write_bytes(data)
    pairs = [(v,f), ('basic',f), (v,'basic'), ('basic','basic')]
    pairs += [(x,f) for x in ('old','mesh','attrs','layer','absent','unknown','bad_entry','invalid')]
    pairs += [(v,x) for x in ('primitive','unknown','bad_entry','truncated','missing')]
    pairs = pairs[i%len(pairs):] + pairs[:i%len(pairs)] + [(v,f)]
    # Large repeated sets must stream over stdin and collapse to one base.
    if i == 223: pairs.extend([(v, f)] * 16384)
    keys = [c + '_b', 'basic_b', 'invalid_b', 'old_b', 'wrong_stage_b', 'truncated_b',
            'absent_b', 'unknown_b', 'bad_entry_b', 'basic_b', c + '_b']
    bases, rest, left = operation('plan', p.plan, directory, chain, pairs, bool(i & 32))
    computes, omitted = operation('compute', p.plan_compute, directory, chain, keys, {keys[0]} if i & 64 else None)
    assert all(left.values()) and all(omitted.values()) and bases and rest and computes
    assert all(isinstance(item, tuple) for item in bases + rest + computes)
    declared = operation('constants', p.constants, directory / (c + '_b.metallib'))
    assert declared == {'stub': (), entry: cc}, declared
    if i % 16 == 0:
        try: operation('constants', p.constants, directory / 'truncated_b.metallib')
        except ValueError: pass
        else: raise AssertionError('accepted truncated public metadata')
    if i % 11 == 0: computes = []
    elif i % 13 == 0: bases = []
    cuts = operation('cuts', p.cut_entries, directory, bases, computes)
    sparse = {('b', b) for n, b in enumerate(bases) if (n+i) % 3 == 0}
    if i & 128: sparse.update(('c', c) for c in computes)
    cmap = p.host_constants('macos', '26.6')
    if i % 5 == 0: cmap['dm_sparse_off'] = (p.abi.SPARSE_OFF_FC, False)
    if i % 7 == 0: cmap['dm_rop_fc'] = (p.abi.BLEND_ROUND_FC, i)
    config = operation('script', p.script, directory, bases, computes, cmap, sparse)
    # Preserve insertion order, including specialization order and bool vs. int.
    wire = json.dumps(config, indent=1).encode()
    output = tree / 'plan.mtl4-json'
    if installed:
        # The first interpreter left this exact reference file in place.
        expected = output.read_bytes()
        assert expected == wire
        direct = tree / 'direct \U0001f680.mtl4-json'
        def write(dest):
            before = calls['direct']
            operation('direct', p._feo_write_script, dest, directory, bases, computes, cmap, sparse)
            assert calls['direct'] == before + 1
        if i & 2:
            # A stale file of the same length must be replaced.
            direct.write_bytes(expected[:-1] + b'!')
        write(direct)
        assert direct.read_bytes() == expected
        if i % 16 < 2:
            os.utime(direct, ns=(1000000000, 1000000000))
            before = direct.stat()
            write(direct)
            after = direct.stat()
            assert (before.st_ino, before.st_mtime_ns) == (after.st_ino, after.st_mtime_ns)
            target = tree / 'unrelated'
            target.write_bytes(b'unchanged')
            link = tree / 'link.mtl4-json'
            link.symlink_to(target)
            try: write(link)
            except ValueError: pass
            else: raise AssertionError('accepted a redirected compiler script')
            assert link.is_symlink() and target.read_bytes() == b'unchanged'
    operation('publish', p.write_script, output, config)
    assert output.read_bytes() == wire
    print(json.dumps([i, bases, rest, left, computes, omitted, sorted(cuts),
                      list(declared.items()), hashlib.sha256(wire).hexdigest()]))

for case in range(224): trial(case)
if installed:
    for action in ('plan', 'compute', 'cuts', 'script', 'constants', 'publish'):
        assert calls[action] >= 224, calls
"#;

fn run(harness: &Harness, mode: &str, work: &Path) -> Result<String> {
    let out = harness.command(work, TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} PSO planning failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and the installed Mac pipeline planner"]
fn pso_planner() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    // The serialized script includes absolute library paths. Rebuild the
    // identical synthetic inputs at the same location in separate interpreters.
    let work = tempfile::tempdir()?;
    let expected = run(&harness, "reference", work.path())?;
    let actual = run(&harness, "installed", work.path())?;
    ensure!(
        expected.lines().count() == 224 && actual.lines().count() == 224,
        "Incomplete PSO comparison"
    );
    for (i, (reference, installed)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(reference, installed, "PSO planner differs in case {i}");
    }
    println!("224 graphics and compute plans, cuts and single-call Metal script writes matched");
    Ok(())
}
