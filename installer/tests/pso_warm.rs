// SPDX-License-Identifier: MIT
//! Compare the prewarm compiler with the pinned builder. Every invocation
//! uses a fake library resolver and fake Xcode tools on synthetic rows.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import contextlib, hashlib, io, json, random, shutil, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'

sessions = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1:] == ['pso-warm'], args[1]
        sessions.append('warm')
sys.addaudithook(audit)

def digest(data):
    return hashlib.sha256(data).hexdigest()

def encoded(value):
    return json.dumps(value, separators=(',', ':')).encode()

def trial(n, mode):
    rng = random.Random(907 + n)
    case = n % 20
    arch = f'applegpu_warm_{n:03d}'
    platform = 'macos' if n % 3 else 'ios'
    size = n // 20 % 5
    fields = p.PIPELINE_FN_FIELDS
    kinds = list(p.PIPELINE_KINDS)
    rng.shuffle(kinds)
    cv = dict(id_type='FunctionConstantIndex', id=dict(data=p.abi.SPARSE_OFF_FC),
              value_type='ConstantBool', value=dict(data=True, spare=n))
    misses = [dict(cv, value=dict(data=1)), dict(cv, id_type='Index'),
              dict(cv, value_type='ConstantUInt'), dict(cv, id=dict(data=n + 99999)),
              dict(cv, value=None), dict(cv, id=None), dict(cv, value=dict(data=False))]
    rng.shuffle(misses)
    name = f'sparse 🚀 {n}'
    if n % 4 == 0: cv['id']['data'] = float(p.abi.SPARSE_OFF_FC)
    source = dict(label=name, function_descriptor='fnd:a', constant_values=misses + [cv] * (1 + n % 2))
    extra = dict(source, label='other', constant_values=misses)
    sfns = [dict(extra, label=name), extra, source]
    if case == 5: sfns.append(dict(extra, label=name + '.sp'))
    if case == 6: sfns.append(dict(extra, label=name))
    if case == 7: sfns = None
    cfg = dict(libraries=[dict(label='synthetic', path='input.metallib')],
               function_descriptors=dict(specialized_function_descriptors=sfns, other=1e-09),
               pipeline_descriptors={}, opaque={'λ': (1 << 90) + n, 'control': '\x7f\t\n'})
    if case == 8: del cfg['function_descriptors']
    entries = []
    count = 1 if case in (1, 9) else 0 if case == 10 else 14 if case == 11 else rng.randrange(4, 11)
    for j in range(count):
        kind = kinds[(j + j // 3) % len(kinds)]
        desc = dict(label=f'{j} λ {n}', index=j, private=[{}, [], 'x\\y', 8.0])
        desc[fields[(n+j) % len(fields)]] = 'fnd:' + name
        desc[fields[(n+j+1) % len(fields)]] = 'fnd:other'
        if case % 2 == 0: desc[fields[(n+j+2) % len(fields)]] = 'fnd:' + name
        desc[fields[(n+j+3) % len(fields)]] = 'fnd:missing'
        desc[fields[(n+j+4) % len(fields)]] = name
        desc[fields[(n+j+5) % len(fields)]] = (False, None, '')[(j+n) % 3]
        cfg['pipeline_descriptors'].setdefault(kind, []).append(desc)
        entries.append(dict(kind=kind, desc=desc))
    before = encoded([cfg, entries])
    if mode == 'helpers':
        desc = entries[0]['desc'] if entries else {}
        fallback = p._prewarm_sparse_fallback(cfg, desc)
        assert fallback is None or isinstance(fallback, tuple)
        add = [extra, dict(extra, label='new'), dict(extra, label='new')]
        changed = p._script_with_extra_sfns(cfg, add + (fallback[1] if fallback else []), {kinds[-1]: [desc]})
        assert before == encoded([cfg, entries])
        return [fallback, changed]

    dst, work = Path('out λ.mtl4a'), Path('compile 🚀')
    partial = Path(str(dst) + '.partial')
    dst.write_bytes(b'previous')
    partial.write_bytes(b'stale')
    work.mkdir()
    (work / 'old').write_bytes(b'old')
    sparse = set()
    trace, output = [], io.StringIO()
    def resolve(paths, lib, real):
        assert paths == [work / 'batch.mtl4-json'] and real == work / 'libraries'
        js, = paths
        trace.append(['resolve', str(lib), digest(js.read_bytes())])
        if case == 12: raise LookupError('library missing')
        if case == 13: raise OSError('library unavailable')
        if case == 14:
            js.write_text('{')
            return
        resolved = json.loads(js.read_text())
        resolved['libraries'][0]['path'] = str(real / 'changed λ.metallib')
        js.write_text(json.dumps(resolved, indent=1))
    def compiler(cmd, stdout, stderr, env):
        assert cmd[:3] == ['xcrun', '-sdk', p.sdk(platform)]
        assert stderr == p.subprocess.STDOUT
        target = Path(cmd[-1])
        trace.append([cmd, str(stdout.name), env['TMPDIR']])
        if cmd[3] == 'metal-pack':
            assert cmd[4:6] == ['-nthreads', '1']
            stdout.write('merge\r\n' + ('λ'*2050 if case == 15 else ''))
            if case == 15: return SimpleNamespace(returncode=7)
            if case == 16: return SimpleNamespace(returncode=0)
            data = b''.join(Path(f).read_bytes() for f in cmd[6:-2])
            target.write_bytes(b'' if case == 17 else data)
            return SimpleNamespace(returncode=0)
        assert cmd[3] == 'metal-tt'
        js = Path(cmd[-3]).read_bytes()
        trace[-1].append(digest(js))
        doc = json.loads(js)
        rows = [d for group in doc['pipeline_descriptors'].values() for d in group]
        def fails(row):
            j = row['index']
            if case in (0, 12, 13, 14, 15, 16, 17): return False
            if case == 18: return len(rows) > 1
            if case == 19 and len(trace) >= 3: raise KeyboardInterrupt('stop')
            if case in (9, 11) or case == 3 and j % 2 == 0: return True
            if case == 2 and j == 1: return True
            if case == 4 and j == 2: return True
            return j % 3 == 0 and not any((row.get(field) or '').endswith('.sp') for field in fields)
        error = any(fails(row) for row in rows)
        stdout.write(f'lead\r\nexit (1): ERROR λ {n}/{len(trace)} ' + '🚀'*(2200 if case == 11 else 205) + '\n')
        target.write_bytes(b'invalid' if error else encoded(rows))
        return SimpleNamespace(returncode=2 if error else 0)

    try:
        with patch.object(p, 'script_libraries', resolve), patch.object(p.subprocess, 'run', compiler), \
             contextlib.redirect_stdout(output):
            try:
                if mode == 'batch':
                    result = p.compile_prewarm_batch(cfg, iter(entries), dst, work, arch, platform, '27.0',
                                                     Path('lib'), sparse_out=sparse if n % 7 else None)
                else:
                    result = p.compile_script(cfg, dst, work, arch, platform, '27.0', size)
                assert all(isinstance(x, tuple) for x in result)
            except (p.PrewarmFailed, KeyboardInterrupt) as e:
                result = type(e).__name__, str(e)
        assert before == encoded([cfg, entries])
        files = {str(f):digest(f.read_bytes()) for f in [dst, partial, *sorted(work.rglob('*'))] if f.is_file()}
        return [result, sorted(sparse), output.getvalue(), trace, work.exists(), files]
    finally:
        dst.unlink(missing_ok=True)
        partial.unlink(missing_ok=True)
        shutil.rmtree(work, ignore_errors=True)

p.vol_space.raw_free_bytes = p.vol_space.free_bytes = lambda _: 1 << 40
for i in range(220):
    for mode in ('helpers', 'script', 'batch'):
        sessions.clear()
        result = trial(i, mode)
        assert len(sessions) == int(installed) * (2 if mode == 'helpers' else 1)
        print(i, mode, digest(encoded(result)), flush=True)
"#;

#[test]
#[ignore = "requires the pinned engine and installed Mac prewarm compiler"]
fn pso_warm() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode} prewarm compiler failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 660 && installed.lines().count() == 660,
        "Incomplete prewarm compiler comparisons"
    );
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b, "Prewarm trace differs");
    }
    println!(
        "220 sparse helper pairs, 220 script builds and 220 prewarm batches matched the pinned builder"
    );
    Ok(())
}
