//! Compare native progress with the pinned driver, including carriage
//! returns and JSON line order. Time and terminal width are deterministic.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import contextlib, io, json, sys, threading
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
seen = set()
def audit(event, args):
    if event == 'subprocess.Popen': raise AssertionError('unexpected progress subprocess')
    if event == 'ctypes.dlsym' and args[1].startswith('feo_progress_'):
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
        seen.add(args[1])
sys.addaudithook(audit)

class Tick:
    def __init__(self): self.once = False
    def wait(self, seconds):
        result, self.once = self.once, True
        return result
    def is_set(self): return False

d.clock = lambda: '09:02:03'
d.time = SimpleNamespace(time=lambda: wall, monotonic=lambda: mono)
d.shutil = SimpleNamespace(get_terminal_size=lambda _: SimpleNamespace(columns=width))
d.threading = SimpleNamespace(RLock=threading.RLock, Event=threading.Event, Thread=Mock())
d.in_ipython = lambda: bool(i&1)

for i in range(224):
    width = (i*31)%133
    unit = ('B', 'files', '', '体', 'batches')[i%5]
    total = (None, 0, 4, 100, 1<<10, (1<<20)-1, 1<<20, (1<<30)-1, 1<<30, i*123456789)[i%10]
    size = total if total is not None else i
    metrics = [d.hms(i*59.999-1), d.size_unit(size), d.amount(size, unit), d.amount(size, 'B')]
    for mode in ('off', 'bar', 'lines', 'json'):
        wall, mono = 100.0+i/8, 60.
        p = d.Progress(mode)
        def advance(dt, real=None):
            global wall, mono
            wall += dt
            mono += dt if real is None else real
        def inspect():
            st = p.cur
            return [p._fields(st), p._eta(st), p._count(st, False), p._line(st, width),
                    p._line(st, 80), st.step, st.done, st.total, st.unit, st.est, st.note]
        with contextlib.redirect_stdout(io.StringIO()) as out:
            p.set(done=0)
            p.plan(i%9)
            p.stage('phase λ '+str(i), step='scan' if i%2 else '', done=0 if i%3 else None,
                    unit=unit, total=total, est=bool(i&4), note='cached 🧪' if i%4 else '')
            first = inspect()
            p.add(1)
            advance(3 if i%2 else 2.999)
            p.set(done=1)
            p.set(done=1)
            p._tick(Tick())
            second = inspect()
            advance(.1)
            p.set(done=2)
            advance(.25, .4 if i%3 else .25)
            p._tick(Tick())
            p.say('two\nlines')
            p.event('extra', note='✓')
            advance(60 if i%2 else 6)
            p._tick(Tick())
            p._tick(Tick())
            p.set(done=3, note='many' if i%3 else '')
            third = inspect()
            p.set(step='pack', total=1000+i, done=0, unit='files', est=True)
            advance(30)
            p.set(done=125, total=1000+i)
            p.set(done=125, total=1001+i)
            p._tick(Tick())
            fourth = inspect()
            # Drop a stale count if the step changes while polling.
            def poll():
                p.set(step='copy', done=1, total=2)
                return {'done': 999}
            stop = threading.Event()
            stop.wait = lambda _: stop.set()
            p._poll(p.cur, poll, stop)
            assert p.cur.done == 1
            advance(-.125, .125)
            p.set(done=3)
            if i%2: p.end('finished', ok=bool(i&2), warn=bool(i&4))
            p.stage('switch', done=1, total=50)
            advance(i*60+0.625)
            p.set(done=25)
            p.set(done=26)
            p.close(ok=bool(i&8))
            p.close()
            p.say('after')
        print(json.dumps([i, mode, metrics, first, second, third, fourth, out.getvalue()]))
# Close a real watcher while its callback is still running. It must
# retain its original stage until the callback returns, then discard it.
d.threading = threading
entered, resume = threading.Event(), threading.Event()
def held():
    global watcher
    watcher = threading.current_thread()
    entered.set()
    resume.wait(5)
    return {'done': 999}
with contextlib.redirect_stdout(io.StringIO()) as out:
    p = d.Progress('json')
    p.stage('old', poll=held, done=0)
    assert entered.wait(5)
    ticker = p.ticker
    p.stage('new', done=2)
    resume.set()
    watcher.join(5)
    assert not watcher.is_alive() and p.cur.done == 2
    p.close()
    ticker.join(5)
    assert not ticker.is_alive()
assert all(json.loads(row).get('done') != 999 for row in out.getvalue().splitlines())
assert seen == ({'feo_progress_open','feo_progress_apply','feo_progress_close'} if installed else set())
"#;

fn probe(h: &Harness, mode: &str) -> Result<String> {
    let scratch = tempfile::tempdir()?;
    let result = h.command(scratch.path(), PROBE, mode)?.output()?;
    ensure!(
        result.status.success(),
        "{mode} progress failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

#[test]
#[ignore = "requires the pinned checkout and installed Mac driver"]
fn driver_progress() -> Result<()> {
    let h = Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let reference = probe(&h, "reference")?;
    let installed = probe(&h, "installed")?;
    ensure!(
        reference.lines().count() == 896 && installed.lines().count() == 896,
        "Incomplete progress comparison"
    );
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(expected, actual, "Progress case {i}");
    }
    println!("224 progress histories matched in each of the four output modes");
    Ok(())
}
