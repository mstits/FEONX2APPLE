//! Compare split reuse and profile inputs with the pinned Python implementation.
//! Synthetic files only. The installed path must never spawn a cache worker.
mod support;
use anyhow::{Result, ensure};

const CASES: usize = 256;

const PROBE: &str = r#"
from pathlib import Path
from types import SimpleNamespace
import json, sys
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
inputs = d.tool_inputs
def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect'): raise AssertionError(event)
    if event == 'ctypes.dlsym' and args[1] == 'feo_driver_build':
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
sys.addaudithook(audit)
if installed:
    calls = set()
    original = d._driver_plan
    def trace(stage, **facts):
        if stage == 'fingerprint': calls.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = trace

def put(path, raw):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(raw)
    return path

repo = Path('test repo')
put(repo / 'dm/gfx/tools/alpha.py', b'from beta import gamma\n')
put(repo / 'dm/gfx/tools/beta.py', b'')
put(repo / 'dm/ios/tools/beta.py', b'')
put(repo / 'dm/games/game.py', b'')
put(repo / 'dm/games/unrelated.py', b'')
for i in range(int(sys.argv[3])):
    put(repo/'dm/gfx/tools/dmsh_build.py', f'import game, alpha, helper{i}\n'.encode())
    put(repo/f'dm/gfx/tools/helper{i}.py', b'import alpha' if i%2 else b'import game')
    work = Path(f"case {i} 'é'")
    pkg, profile = work/'split/pkg.v2', work/'profile'
    payload = put(pkg/'nested/a.bin', bytes([i, 0, 255]))
    put(pkg/'nested.d/a.bin', b"\0" * (1 + i))
    if i%3:
        (pkg/'link').symlink_to('nested/a.bin')
        (pkg/'dangling').symlink_to('absent')
    for name in ['game.tsv', 'patches.py', 'c1_full.tsv', 'cb_extent.tsv', '.hidden', "a'\t漢"]:
        put(profile/name, bytes([i]))
    (profile/'nested').mkdir()
    (profile/'linked').symlink_to('game.tsv')
    (profile/'absent').symlink_to('missing')
    if i%7 == 0: put(profile/'extra.tsv', bytes([i]))
    generated, require = bool(i&1), bool(i&2)
    override = work/'alternate' if i&4 else None
    # Separate callback paths from g.dir, as in redirected profile tables.
    registered = work/'registered' if i&16 else profile
    g = SimpleNamespace(dir=profile, id=f'{i:016X}', table=registered.joinpath,
                        words=lambda *a:['main',str(i)], values=lambda *a: i%3,
                        pairs=lambda *a:[('first',str(i)),('last','b')],
                        get=lambda key, default: f'{key}={i}')
    if generated:
        for j, name in enumerate(inputs.SPLIT_GENERATED_TABLES):
            if j == 0 or require or (i+j)%3:
                put((override or profile)/name, bytes([i,j]))
        required = (override or profile)/'shader_map.tsv'
    else:
        for j, name in enumerate(inputs.SPLIT_SIDE_TABLES):
            folder = registered if (i & (32 << j)) else pkg.parent
            if override and i&128: folder = override
            required = put(folder/name, bytes([i,j]))
    key = inputs.split_input_key([i, 'options'], g, write_tables=generated, fingerprint_fn=d.fingerprint)
    stamp = pkg.with_name(pkg.name+'.key') if i&8 else work/'custom.in'
    output = pkg.with_name(pkg.name+'.outputs.key') if i&8 else work/'custom.out'
    options = dict(write_tables=generated, tables_dir=override, require_all_tables=require)
    if not i&8: options.update(key_file=stamp, output_key_file=output)
    suffix = ('', '\n', '\r  \x1c  note  \r\n', '\r\n é\r\nline\rtail\x1f ')[i//8%4]
    if i%5 == 0:
        link = put(stamp.with_name('source.key'), (key + suffix).encode())
        stamp.symlink_to(link.name)
    else:
        put(stamp, (key + suffix).encode())
    expected = inputs.split_output_key(pkg, g, write_tables=generated, tables_dir=override)
    put(output, (expected+'\rignored').encode())

    def cache(value):
        if installed: return d.split_cache_valid(pkg, g, value, **options)
        return inputs.split_cache_valid(pkg, g, value, **options, fingerprint_fn=d.fingerprint, package_key_fn=d.package_key)

    package = d.package_key(pkg)
    hit = cache(key)
    assert hit == (d.reused(stamp,key), package) and hit[0] is not None, (i,hit)
    profile_files, chain = d.profile_files(g), d.chain_files(repo)
    assert all(isinstance(path, Path) for path in profile_files + chain)
    results = [i, key, package, hit, cache(None), cache(''), cache(key+'!'),
               d.last_note(stamp), d.last_note(work/'missing'), d.reused(stamp,'bad'),
               profile_files, chain, d.fingerprint(('files',profile_files),d.translator_key(payload)),
               d.split_output_key(pkg, g, write_tables=generated),
               d.split_output_key(pkg, g, "quoted'\n"+str(i), write_tables=generated)]
    # Same-length edits, stale output stamps, and incomplete tables.
    for path in (payload, output, required):
        data = path.read_bytes()
        path.write_bytes(b'x'*len(data))
        results.append(cache(key))
        path.unlink()
        results.append(cache(key))
        path.write_bytes(data)
    assert cache(key) == hit
    stamp.unlink()
    results.extend([cache(key), d.reused(stamp, key), d.last_note(stamp)])
    print(json.dumps(results, default=str))
if installed:
    assert {'items', 'cache', 'package', 'output', 'profile', 'chain', 'last_note', 'reused'} <= calls, calls
"#;

#[test]
#[ignore = "requires the pinned engine, installed Mac build driver and packer module"]
fn driver_fingerprint() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = harness
            .command(work.path(), PROBE, mode)?
            .arg(CASES.to_string())
            .output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        ensure!(
            text.lines().count() == CASES,
            "Incomplete {mode} cache trials"
        );
        Ok(text)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(before == after, "Cache case {i} changed\n{before}\n{after}");
    }
    println!("{CASES} split reuse, profile and tool inputs matched the pinned cache");
    Ok(())
}
