//! Compare every compiler call, recovery, failure report, saved archive
//! and shared function history. The mock compiler accepts synthetic items only.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import hashlib, json, random, sys
from pathlib import Path
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'

sessions = 0
def audit(event, args):
    global sessions
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1:] == ['pso-batch']
        sessions += 1
sys.addaudithook(audit)

def trial(n):
    rng = random.Random(3829 + n)
    case = n % 16
    count = rng.randrange(5, 105)
    if case == 1: count = 1
    if case == 2: count = 0
    if case == 3: count = 1000
    items = list(range(count))
    failing = set(rng.sample(items, min(count, rng.randrange(1, 13))))
    if case in (0,4,5): failing.clear()
    if case in (6,7,8): failing = set(items)
    if case in (9,10,11): failing = set(range(n % 5, count, 6))
    if case in (12,13,14): failing = {0}
    shared = ('pixel', 'shared')
    def functions(i):
        pixel = shared if i in failing or case == 5 else ('pixel', i)
        return (('vertex', i % 7), pixel)

    trace, failed, clean, saved = [], set(), set(), []
    if case in (5,6,7,8,9,12): failed.add(shared)
    if case == 0 and n % 32: failed.add(('unrelated', n))
    if case in (3,9,10): clean.add(('vertex', 2))
    def state(): return [sorted(map(str, failed)), sorted(map(str, clean))]
    def run(group):
        trace.append(['try', group])
        if case == 4 and len(group) > 1: return 'only failed together'
        if case == 12 and len(group) == 1: raise InterruptedError('compiler cancelled')
        if failing.intersection(group):
            return f'failed {n} at trial {len(trace)}\nerror: λ with spaces  '
    def recover(i, why):
        trace.append(['recover', i, why])
        if case in (7,13) or case == 3 and i % 3 == 0: return None
        return 'failed again'
    def bad(i, why):
        trace.append(['bad', i, why])
    def save():
        if case == 14: raise OSError('save failed')
        trace.append(['save', len(saved)])
        saved.append(len(saved))
        return 'piece ' + str(len(saved))
    def merge(pieces): trace.append(['merge', pieces])

    pieces = (n // 16) % 4
    before = sessions
    try:
        result = p.isolate(items, run, on_start=lambda size:trace.append(['start',size]),
              item_fns=functions if case != 15 else None, known_bad=failed, ever_clean=clean,
              on_bad=bad, recover=recover if n % 3 or case in (7,13) else None,
              save_piece=save if pieces & 1 else None, merge_pieces=merge if pieces & 2 else None,
              max_failed=1 if case == 11 else None,
              max_total=2 if case == 8 else None)
    except (p.IsolateFailed, OSError) as e: result = [type(e).__name__, str(e)]
    assert sessions - before == int(installed and case != 0)
    return [result, state(), trace]

for n in range(256):
    raw = json.dumps(trial(n), separators=(',', ':')).encode()
    print(hashlib.sha256(raw).hexdigest())
"#;

#[test]
#[ignore = "requires setup and pinned Metal builder"]
fn pso_batch() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let trials = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let out = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} retry trials failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let reference = trials("reference")?;
    let installed = trials("installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete batch trials"
    );
    for (case, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(a == b, "Metal retry trial {case} diverged");
    }
    println!("256 Metal isolation and recovery traces matched the pinned builder");
    Ok(())
}
