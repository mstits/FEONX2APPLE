//! Differential prewarm exports. Stub only the Metal compiler. Exercise
//! per-kind positions, cache replay, sparse fallbacks and app-facing files.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import contextlib, hashlib, io, json, os, random, struct, sys, tempfile
from pathlib import Path
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'
os.environ['DM_PSO_ARCH_TRIM'] = '0'
workers = 0
def audit(event, args):
    global workers
    if event == 'subprocess.Popen' and args[1][1:] == ['pso-records']:
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        workers += 1
sys.addaudithook(audit)

def trial(n, directory):
    rng = random.Random(9831 + n)
    case = n % 16
    export, out, work = [directory / s for s in ('inputs ü', 'app', 'cache')]
    for d in (export, out, work): d.mkdir()
    archs = ['applegpu_fixture', 'applegpu_two'][:1 + (n % 7 == 0)]
    size = rng.choice([4, 7, 13, 23])
    entries = []
    for i in range(size * 2 + n % 5):
        e = dict(kind=rng.choice(p.PIPELINE_KINDS), desc=dict(label=f'case-{n}-row-{i}'),
                 key=f'{(1<<64)-1-i:016X}', sparse_fallback_key=f'{i+1:016x}')
        if case == 1 and i % 3 == 0: e.pop('sparse_fallback_key')
        if case == 2: e['sparse_fallback_key'] = '0'
        if case == 3 and i % 2 == 0: e.pop('key')
        if case == 4: e['key'] = ''
        if case == 5 and i: e['key'] = entries[0]['key']
        if case == 6 and size <= i < 2 * size:
            e.update(kind=entries[i-size]['kind'], desc=entries[i-size]['desc'])
        entries.append(e)
    doc = dict(pipelines=entries)
    (export / 'prewarm.tsv').write_text(f'fixture\t{n}\nfiles\t999\n')
    trace, results, previous = [], [], {}
    def compiler(config, batch, dst, folder, arch, platform, osmin, lib, sparse_out):
        ordered = [(pos, e['kind'], e['desc']['label']) for pos, e in p.prewarm_positions(iter(batch))]
        trace.append((arch, ordered))
        dst.write_bytes(json.dumps(config, sort_keys=True).encode())
        omitted = []
        for i,(pos, kind, label) in enumerate(ordered):
            if case == 7 or (case != 0 and i % 5 == 2):
                omitted.append((pos, kind, f'compiler λ\t{label}'))
            if case in (1,2) or (case != 0 and (i + n + archs.index(arch)) % 3 == 0):
                sparse_out.add((pos, kind))
        return omitted[::-1]
    p.compile_prewarm_batch = compiler
    def run():
        before = workers
        (export / 'prewarm_export.json').write_text(json.dumps(doc))
        with contextlib.redirect_stdout(io.StringIO()):
            files, failed = p.prewarm_compile(export, out, archs, 'macos', '27.0', 'test', work, directory, size)
        assert workers - before == int(installed), (n, workers, before)
        artifacts = []
        for parent in (work, out):
            for f in sorted(parent.rglob('*')):
                if not f.is_file(): continue
                rel = str(f.relative_to(directory))
                data = f.read_bytes()
                identity = f.stat().st_ino, f.stat().st_mtime_ns
                artifacts.append((rel, hashlib.sha256(data).hexdigest(), previous.get(rel) == identity))
                previous[rel] = identity
                if f.suffix == '.keys':
                    magic, complete, count = struct.unpack_from('<8sII', data)
                    assert magic == b'DMPSOIX2' and complete in (0,1)
                    assert count and len(data) == 16 + 8 * count
        results.append(([[path.name for path in group] for group in files.values()], failed, trace[:], artifacts))
        trace.clear()
    run()
    folder = work / 'prewarm' / archs[0]
    failed = sorted(folder.glob('*.failed'))[0]
    if case == 8: failed.write_text('kind\tlegacy reason\n')
    if case == 9: failed.write_text(p.SPARSE_FALLBACK_TAG + '\n+1\trender\tbad position\n')
    if case == 10: failed.unlink()
    if case == 11: failed.write_text(p.SPARSE_FALLBACK_TAG + '\r\n# comment\r\n\n0\tmesh\twhy\twith tabs\r')
    if case == 12: failed.with_suffix('.sparse').write_text('# comment\n1\tmesh\n1\tmesh\n-1\tbad\nx\nbad\trow\n')
    if case == 13: failed.with_suffix('.key').write_text('stale\n')
    if case == 14: failed.with_suffix('.mtl4a').write_bytes(b'')
    if case == 15:
        # Preserve the Metal script's per-kind order while changing both
        # interleaving and host keys. Cached omissions must follow the kind.
        entries[:size] = sorted(entries[:size], key=lambda e: e['kind'])
        for i,e in enumerate(entries):
            e['key'] = f'{n*1000 + i + 100:016x}'
            e['sparse_fallback_key'] = f'{n*1000 + i + 600:016x}'
    run()
    if n % 3 == 0: run()
    if n < 16:
        # Standalone callers use the same record operations as the worker.
        index = directory / 'trial.keys'
        old = directory / 'old.keys'
        p.update_prewarm_keys(index, entries)
        if index.exists():
            os.link(index, old)
            original = old.read_bytes()
            p.update_prewarm_keys(index, entries)
            assert os.path.samefile(index, old)
            results.append((original.hex(), p.prewarm_index(index, len(entries))))
            p.write_bytes_changed(index, b'new bytes')
            assert old.read_bytes() == original and index.read_bytes() == b'new bytes'
        p.update_prewarm_keys(index, [dict(key='0'), {}])
        assert not index.exists()
        results.append((p.prewarm_omissions(failed), sorted(p.prewarm_sparse_fallbacks(failed.with_suffix('.sparse')))))
    return hashlib.sha256(json.dumps(results, separators=(',', ':')).encode()).hexdigest()

for n in range(224):
    with tempfile.TemporaryDirectory(dir='.') as d:
        print(trial(n, Path(d)))
"#;

#[test]
#[ignore = "requires the pinned engine and installed prewarm records worker"]
fn pso_records() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let trials = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let out = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} prewarm records trial {} failed: {}",
            out.stdout.iter().filter(|&&b| b == b'\n').count(),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let expected = trials("reference")?;
    let actual = trials("installed")?;
    ensure!(
        expected.lines().count() == 224 && actual.lines().count() == 224,
        "Incomplete prewarm records trials"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        ensure!(a == b, "Divergent prewarm records at trial {i}");
    }
    println!(
        "224 synthetic prewarm exports matched, including cached failures and sparse fallback indices"
    );
    Ok(())
}
