// SPDX-License-Identifier: MIT
//! Compare compiler commands, volume accounting and full failure logs
//! against the pinned builder using synthetic files and subprocesses.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import contextlib, errno, hashlib, io, json, os, re, shutil, sys, tempfile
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
        assert args[1][1:] == ['pso-tools'], args[1]
        sessions.append('tools')
sys.addaudithook(audit)

def outcome(call):
    try: return call()
    except (SystemExit, OSError, p.CompileFailed, p.IsolateFailed, IndexError) as e:
        return type(e).__name__, str(e)

def digest(data):
    return hashlib.sha256(data).hexdigest()

def files(work):
    return [(str(f), digest(f.read_bytes()) if f.is_file() else None) for f in sorted(work.rglob('*'))]

def trial(i, base):
    arch = f'applegpu_test_{i:03d}'
    platform = 'macos' if i%3 else 'ios'
    count = (1, 1000, 21845, 21846, 32768, 65536, i*137)[i%7]
    needed = p.space_needed(count)
    case, merge = i%8, i//3%6
    work, local = base/'work λ', base/'local 🚀'
    work.mkdir(); local.mkdir()
    trace, results = [], []
    target = work/'piece.mtl4a'
    script = work/'input.mtl4-json'
    script.write_text('{}')
    target.write_bytes(b'obsolete')
    mount = ('apfs', 'nfs', 'smbfs', 'exfat', 'msdos')[i%5]
    low = False
    def fs(path):
        trace.append(['fs', str(path)])
        if Path(path) == work: return mount
        if Path(path) == local and i%4 == 1: return 'smbfs'
        if Path(path) == Path(tempfile.gettempdir()) and i%4 == 2: return 'exfat'
        return 'apfs'
    def free(path):
        trace.append(['free', str(path)])
        if Path(path) == work:
            return (needed - 1 if case == 0 else 1 << 29 if case == 1 else needed)
        return 0 if low or (i%4 == 2 and Path(path) == local) else 1 << 42
    def raw(path):
        trace.append(['raw', str(path), target.exists(), (work/'late.airp').exists()])
        return (1<<30) - int(case == 3)
    def invoke(cmd, **kw):
        trace.append(['cmd', cmd])
        if 'capture_output' in kw:
            if '-version' in cmd:
                assert kw == dict(capture_output=True,text=True)
                text = '' if i%13 == 4 else f'  tool λ {i}\r\nignored 🚀\n'
                return SimpleNamespace(returncode=2 if i%9 in (2,3) else 0,
                                       stdout=text, stderr=' missing SDK \n' if i&1 else '')
            assert kw == dict(capture_output=True,text=True,check=True)
            return SimpleNamespace(stdout=f' {25+i%5}.{i%10}.1\n')
        assert kw['stderr'] == p.subprocess.STDOUT and kw['env']['TMPDIR'] == str(work)
        out, log = Path(cmd[-1]), kw['stdout']
        trace.append([str(log.name), log.mode])
        log.write(f'first line {i}\r\n' + 'λ🚀'*(1040 if i%3 == 1 else 4) + '\rfinal\n')
        if 'metal-tt' in cmd:
            assert not target.exists()
            assert cmd[-3:] == [str(script), '-o', str(target)]
            (work/'late.airp').write_bytes(b'new')
            if case != 4: out.write_bytes(b'' if case == 5 else b'output')
            return SimpleNamespace(returncode=-11 if case in (2,3) else 0)
        assert cmd[3:6] == ['metal-pack','-nthreads','1']
        if merge != 3:
            out.write_bytes(b'' if merge == 4 else b''.join(Path(f).read_bytes() for f in cmd[6:-2]))
        return SimpleNamespace(returncode=7 if merge==2 else 0)

    old = ('translate-old','stale.airp','multiple-functions-input-a.metallib','specialize-x.metallib',
           'function-constants-specialization-z.airc','applegpu-nt-3.out')
    for name in old: (work/name).write_bytes(b'junk')
    for name in ('readme','file.airp.bak','translate','other.metallib','important.out','other.airc'):
        (work/name).write_bytes(b'keep')
    (work/'translate-tree').mkdir()
    (work/'translate-tree/a').write_bytes(b'old')
    chosen = '' if i%11 == 3 else '  '+str(local.resolve())+'  '
    messages = io.StringIO()
    with contextlib.redirect_stdout(messages), patch.dict(os.environ, WORK=chosen), \
         patch.multiple(p.vol_space, fs_type=fs, free_bytes=free, raw_free_bytes=raw), \
         patch.object(p.subprocess, 'run', invoke), p.Scratch(work) as scratch:
        results.append(outcome(lambda: p.tool_version(platform)))
        results.append(p.os_min_default(platform))
        results.append(outcome(lambda: p.compile_archive(script, target, work, arch, platform, '26.0', count)))
        assert all(not (work/name).exists() for name in old)
        assert not (work/'translate-tree').exists()
        results.append(files(work))
        p.clear_temporaries(work)
        assert not (work/'late.airp').exists()
        pieces = [work/f'input {j}.mtl4a' for j in range(1 if merge == 0 else 2+i%4)]
        for j,f in enumerate(pieces): f.write_bytes(bytes([j])*7)
        log = work/f'metal-pack.{arch}.log'
        log.write_text('earlier log\n')
        combined = work/'joined.mtl4a'
        results.append(outcome(lambda: p.pack_pieces(pieces, combined, work, arch, platform)))
        results.append(files(work))

        src, dst = work/'src', work/'folder'/'published'
        src.write_bytes(b'published')
        if i%2:
            dst.parent.mkdir()
            dst.write_bytes(b'old')
        replace, copy = os.replace, shutil.copyfile
        def move(a, b):
            if Path(a)==src and i%3: raise OSError(errno.EXDEV,'cross volume')
            return replace(a,b)
        def transfer(a, b):
            if i%3 == 2:
                Path(b).write_bytes(b'partial')
                raise OSError('disk full')
            return copy(a,b)
        with patch.object(p.os,'replace',move), patch.object(p.shutil,'copyfile',transfer):
            results.append(outcome(lambda: p.publish(src,dst)))
        assert src.exists() == (i%3 == 2)
        results.append(files(work))

        results.append(str(p.local_scratch_root(needed)))
        low = i%6 == 1
        names = ['batch-01','batch-01','merge-02','merge-03']
        for j,name in enumerate(names):
            if j == 1: low = False
            if j == 2: low = i%3 != 0
            lease = scratch.sub(name, needed)
            results.append(str(lease))
            if lease is not None:
                assert lease.is_dir() and not list(lease.iterdir())
                (lease/'marker').write_bytes(b'temporary')
        assert messages.getvalue().count('[RED]') <= 1
    scratch.close()
    assert not list(local.iterdir()) and not list(Path(tempfile.gettempdir()).glob('pso_offline-*'))
    if installed: assert sessions == ['tools'], sessions
    data = json.dumps([results, trace, messages.getvalue()], sort_keys=True, ensure_ascii=False)
    return re.sub(r'pso_offline-[a-zA-Z0-9_-]+', 'pso_offline-TEMP', data)

for i in range(224):
    sessions.clear()
    base = Path('fixture')
    base.mkdir()
    try: print(i, digest(trial(i, base).encode()), flush=True)
    finally: shutil.rmtree(base)

# A scratch callback on one thread can fail while a different worker still
# needs its compiler inputs. The root survives until the caller drains them.
sessions.clear()
local = Path('local').resolve()
local.mkdir()
with contextlib.redirect_stdout(io.StringIO()), patch.dict(os.environ, WORK=str(local)), \
     patch.object(p.vol_space,'fs_type',lambda path: 'smbfs' if str(path)=='remote' else 'apfs'), \
     patch.object(p.vol_space,'free_bytes',lambda path: 1<<42), p.Scratch('remote') as scratch:
    with p.concurrent.futures.ThreadPoolExecutor(2) as workers:
        folders = list(workers.map(scratch.sub, [f'batch-{i}' for i in range(8)]))
        assert len(set(folders)) == 8 and len({f.parent for f in folders}) == 1
        for f in folders: (f/'input').write_bytes(b'active')
        with patch.object(p.vol_space,'free_bytes',side_effect=OSError('volume interrupted')):
            err = workers.submit(scratch.sub, 'abort').exception(timeout=10)
        assert isinstance(err, OSError) and str(err)=='volume interrupted'
        assert all((f/'input').read_bytes()==b'active' for f in folders)
assert not list(local.iterdir())
local.rmdir()
if installed: assert sessions == ['tools']
sessions.clear()
with patch.object(p.subprocess, 'run', lambda *a, **kw: SimpleNamespace(stdout='27.1', returncode=0)):
    assert p.os_min_default('macos') == '27.0'
if installed: assert sessions == ['tools']
"#;

#[test]
#[ignore = "requires the pinned engine and installed offline Metal tools"]
fn pso_tools() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let work = tempfile::tempdir()?;
    let run = |mode| -> Result<String> {
        let output = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode} Metal tools failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    assert_eq!(reference.lines().count(), 224);
    assert_eq!(installed.lines().count(), 224);
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Metal tools differ in trial {i}");
    }
    println!("224 compiler, pack, scratch and publication trials matched the pinned builder");
    Ok(())
}
