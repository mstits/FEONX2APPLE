//! Compare the compiler protocol, probe files, cache behavior and diagnostics
//! against the pinned tool. Popen is replaced before any compile can run.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, concurrent.futures, contextlib, io, json, os, shutil, subprocess, sys
from pathlib import Path
from unittest.mock import patch

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
installed = sys.argv[2] == 'installed'
calls = collections.Counter()
if installed:
    import dmsh_abi
    invoke = dmsh_abi._feo_shader
    def count(stage, action, **fields):
        assert stage == 'pch'
        calls[action] += 1
        return invoke(stage, action, **fields)
    dmsh_abi._feo_shader = count

import dmsh_pch as pch
assert not calls and Path(pch.__file__) == tools / 'dmsh_pch.py'
assert isinstance(pch.SAMPLED, tuple) and isinstance(pch.WRITTEN, tuple)
assert isinstance(pch.CLASSES, list) and len(pch.CLASSES) == 21
print(json.dumps([pch.SAMPLED, pch.WRITTEN, pch.CLASSES, pch.HEADER, pch.PROBE]))

def directory(prefix, dir):
    assert prefix == 'pch_' and dir == 'work λ'
    path = Path(dir) / (prefix + str(i))
    path.mkdir(parents=True)
    return str(path)

def cleanup(fn, name, **kwargs):
    assert fn is shutil.rmtree and kwargs == dict(ignore_errors=True)
    cleanups.append(name)

class Process:
    def __init__(self, args, **opts):
        assert pch._spawn_lock.locked()
        self.args, self.code = args, 0
        if hasattr(opts.get('stdin'), 'read'):
            assert args[-5:-1] == ['-x', 'metal', '-', '-o']
            opts['stdin'] = opts['stdin'].read()
            assert opts['stdin'] == source and str(msl) not in args
        trace.append(('start', args, opts))
    def __enter__(self): return self
    def __exit__(self, *args): trace.append('exit')
    def kill(self): trace.append('kill')
    def wait(self):
        trace.append('wait')
        return self.code
    def communicate(self, data, timeout):
        assert not pch._spawn_lock.locked()
        trace.append(('communicate', data, timeout))
        if self.args[0] == 'worker':
            if i % 5 == 1: raise subprocess.TimeoutExpired(self.args, timeout)
            if i % 5 == 2: raise KeyboardInterrupt()
            self.code = -7 if i % 5 == 3 else i % 2
            return b'output', b'\xffmessage'
        out = Path(self.args[-1])
        if self.args[-3] == '-':
            fast = '-include-pch' in self.args
            self.code = (17 if fast else 33) if fail & (1 if fast else 2) else 0
            if not self.code: out.write_bytes(source)
            return b'', b'\xffwarning\n' if fast else None

        assert (out.parent / 'prefix.h').read_bytes() == pch.HEADER.encode()
        assert (out.parent / 'probe.metal').read_bytes() == pch.PROBE.encode()
        stage = ('prefix.pch','plain.air','header.air').index(out.name)
        if mode == stage + 1:
            self.code = stage + 1
            return '', '\u001d \n' + 'Error λ🚦' * (1 + i%37) + '\t\u2002'
        if mode == 5 and stage == 1 + (i//8)%2:
            return '', ''
        # Include empty files and changes after the first NUL byte. Ensure
        # the plain result is captured before the second compiler starts.
        value = b'' if mode == 7 else bytes([i, 0, 255, i ^ 171])
        if stage == 2:
            if i & 32: (out.parent / 'plain.air').write_bytes(b'replaced')
            if mode == 4: value += b'\0'
        out.write_bytes(value)
        return '', ''

def attempt(fn, *args, **kwargs):
    try:
        value = fn(*args, **kwargs)
    except subprocess.CalledProcessError as e:
        return ['error', e.cmd, e.returncode, e.output, e.stderr]
    except (KeyboardInterrupt, subprocess.TimeoutExpired, FileNotFoundError, ValueError) as e:
        return [type(e).__name__, str(e)]
    if isinstance(value, subprocess.CompletedProcess):
        return ['ok', value.args, value.returncode, value.stdout, value.stderr]
    return value

def streams(i):
    opts = dict(stdin=0 if i&4 else None, stdout=1 if i&8 else None, stderr=2 if i&16 else None,
                pass_fds=(3,4) if i&32 else (), text=bool(i&128))
    if i&64: opts['close_fds'] = bool(i&128)
    a = attempt(pch.spawn_run, ['worker', str(i)], input=b'' if i&1 else None,
                capture_output=bool(i&2), timeout=i+1, check=bool(i&128), **opts)
    b = attempt(pch.spawn_run, ['worker', 'checked'], input=b'data', timeout=0.25,
                capture_output=True, check=True)
    return a, b

def compiles(i):
    metal = ['mock-metal', '-isysroot', 'sdk λ', '-c', f'-DCASE={i}']
    if i & 8: metal += ['-cc1', '-c']
    if i & 16: metal += ['-O1', '-fbracket-depth=1024']
    if mode in (0, 7) and i & 32: metal += [Path('extra argument'), b'-c']
    if i & 64: metal = tuple(metal)
    os.environ['DMSH_PCH'] = '0' if mode == 6 else ('0 ' if i&128 else '1')
    if mode == 5:
        missing = attempt(pch.make, metal)
        assert missing[0] == 'FileNotFoundError'
        return missing
    result = []
    for n in range(2):
        air = Path(f'{i} {n}.air')
        result.append(attempt(pch.compile, metal, msl, air))
        result.append(air.read_bytes() if air.exists() else None)
    cached = pch.header(metal)
    assert bool(cached) == (mode in (0, 7))
    assert len(pch._headers) == int(mode != 6)
    os.environ['DMSH_PCH'] = '0'
    assert pch.header(metal) is None
    return result, cached

os.environ['WORK'] = 'work λ'
with patch.object(subprocess, 'Popen', Process), patch.object(pch.tempfile, 'mkdtemp', directory), \
     patch.object(pch.atexit, 'register', cleanup):
    for i in range(256):
        mode, fail = i%8, (i//8)%4
        trace, cleanups = [], []
        pch._headers.clear()
        source = b'\xffsource\0' + bytes([i]) * (i%11)
        msl = Path('shader δ.metal')
        msl.write_bytes(source)
        stdout, raw = io.StringIO(), io.BytesIO()
        stderr = io.TextIOWrapper(raw, encoding='utf-8')
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            responses = [streams(i), compiles(i)]
        stderr.flush()
        assert len(cleanups) == int(mode != 6)
        assert stdout.getvalue().count('note:') == int(mode in (1, 2, 3, 4))
        print(json.dumps([responses, trace, cleanups, stdout.getvalue(), raw.getvalue()],
                         default=repr, sort_keys=True, separators=(',', ':')))
        for d in cleanups: shutil.rmtree(d)

# Parent builds headers before workers fork. A worker gets a fresh spawn
# lock and every caller of one convention reuses the same cache entry.
old = pch._spawn_lock
with old:
    pch._reset_spawn_lock()
    assert not pch._spawn_lock.locked()
pch._headers.clear()
os.environ.pop('DMSH_PCH')
seen = []
def make(metal):
    assert pch._lock.locked()
    seen.append(metal)
    return metal[-1] + '.pch', None
commands = [['mock-metal', '-c', str(i%4)] for i in range(64)]
with patch.object(pch, 'make', make), concurrent.futures.ThreadPoolExecutor(4) as pool:
    assert list(pool.map(pch.header, commands)) == [c[-1]+'.pch' for c in commands]
assert len(seen) == 4
if installed:
    assert calls['probe'] == 224 and calls['reject'] == 96 and calls['verify'] == 96, calls
    assert calls['compile'] == 2 and calls['notice'] == 128, calls
    assert calls['error'] > 0 and calls['streams'] > 100, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} Metal header trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_pch() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-pch", "dm/gfx/tools/dmsh_pch.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 257 && actual.lines().count() == 257,
        "Incomplete Metal precompiled header comparison"
    );
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(got, want, "Metal header comparison row {i}");
    }
    println!("Metal header literals and 256 mocked compiler and spawn scenarios matched");
    Ok(())
}
