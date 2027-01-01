//! Compare the pinned scanner with in-process program and version selection.
//! All package handles and profile rows are synthetic. No helper is launched.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
from collections import Counter
from pathlib import Path
import json, sys
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root/'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root/'scripts/build_ipa_from_nsp.py'
def audit(event, args):
    if event in ('socket.connect','subprocess.Popen'): raise AssertionError(event)
sys.addaudithook(audit)
calls = Counter()
if installed:
    original = d._driver_plan
    def direct(stage, **facts):
        if stage == 'selection': calls[facts['op']] += 1
        return original(stage, **facts)
    d._driver_plan = direct

class OpenGame:
    def __init__(self, *paths):
        events.append(('open', paths))
        if fault == 0: raise OSError('cannot open input')
        if fault == 1: raise d.pack_nup.Error('missing inventory')
        self.path = ', '.join(map(str,paths))
        self.application = app
        self.apart = set()
        self.closed = False
        opened.append(self)
    def close(self):
        assert not self.closed
        self.closed = True
        events.append(('closed',sorted(self.apart)))

def scan(game, program):
    events.append(('scan',program))
    slot = default if program is None else program
    if slot not in ids: raise d.pack_nup.Error(f'unknown program {slot}')
    if fault == 2: raise OSError('cannot read input')
    if fault == 3 or (fault == 4 and program is not None): raise d.pack_nup.Error('bad inventory')
    game.siblings = {j:(pid,None,{}) for j,pid in ids.items() if j != slot}
    return ids[slot], base, updates, dlc

def inventory(path):
    if i%31 == 0: raise d.pack_dump.Error('bad folder')
    return app, updates, dlc, base, app+4096, programs, dump_ids

def versions(application, root, rows, package):
    assert not programs and not package
    return application, root, sorted(rows.items())

def lookup(name):
    visits.append(name)
    if name not in profiles: raise SystemExit('absent')
    return profiles[name]

def family(probe):
    visits.clear()
    try: pid, fam = probe()
    except d.BuildError as e:
        events.append(('failure',str(e)))
        return
    finally:
        assert len(set(visits)) <= 2
        if installed: assert len(visits) == len(set(visits)), visits
    game = fam.pop('nup',None)
    if game:
        assert game is opened[0] and not game.closed
        events.append(('apart', sorted(game.apart)))
    for v,p in fam['updates']: assert p is updates[v]
    for tid, version, p in fam['dlc']: assert version is None and p is dlc[tid]
    events.append(('family',pid,fam))
    if game: game.close()

d.say = lambda note:events.append(('note', note))
d.gamemod.load = lookup
d.pack_nup.Game, d.pack_nup.scan = OpenGame, scan
# The installed folder reader batches the pinned scanner's separate calls.
d.pack_dump.inventory, d.pack_dump.select_versions = inventory, versions
d.pack_dump.scan = lambda p:inventory(p)[:3]
d.pack_dump.base_of = lambda p:base
d.pack_dump.programs = lambda p:programs
d.pack_dump.program_id = lambda p:dump_ids[int(p.parents[1].name[1:])]
d.pack_dump.identities = lambda *a:(app,app+4096)
d.pack_dump.version_program_id = lambda path,owner:owner
d.pack_dump.has_code = lambda path:True

for i in range(768):
    events, opened, visits = [], [], []
    fault = i%16
    app = (0xFF00000000000000 if i%3 else 0x0100000000000000) + (i<<16)
    ids = {3:app+3,0:app,1:app+1}
    default = (3,1,0)[i%3]
    paths = [Path('file ü.nup'),Path('second.nup'),Path('third.nup')][:1+(i//3)%3]
    parent = (app,app+1,app+3,0,None)[(i//4)%5]
    profiles = {}
    for j,pid in ids.items():
        if (i+j)%13:
            profiles[f'{pid:016X}'] = dict(
                programs=f'1={app+1:016x} 2=bogus ３={app+3:016X}' if (i+j)%3 else None,
                program_of=f'{parent:016x}' if parent is not None else 'bad')
    want = (None,None,app,app+1,app+3,app+9,0)[(i//2)%7]
    program = (None,None,None,0,1,3,4,-1,1<<100)[(i//7)%9]
    packed = (None,app,app+1,app+3)[(i//9)%4]
    base = None if i%5==0 else Path('input/base')
    updates = {v:Path('updates')/str(v) for v in (65536+i,2,17)}
    dlc = {app+4096+n:Path(f'extra {n}') for n in (9,1,5)[:i%4]}
    family(lambda:d.scan_nup(paths,want,program,packed))
    assert all(game.closed for game in opened)
    programs = {} if i%6==0 else {j:Path(f'p{j}') for j in ids if j != 3 or i%2}
    dump_ids = {j:ids[j] for j in programs}
    package = ('','v0','v7','v0','v00')[(i//5)%5] if programs else ''
    family(lambda:d.scan_dump(Path('dump Ω'),want,package,program,packed))

    # Include repeated update numbers, a nonzero base and update-only inputs.
    rows = list(updates.items()) + [(2,Path('later/two'))]
    if i%4: rows.append((0,Path('later/zero')))
    fam = dict(base=base,base_version=(0,2,9)[(i//2)%3],updates=rows,extracted=bool(i%2))
    have = d.nsp_versions(fam)
    events.append(('have',list(have.items())))
    choices = list(reversed(have)) if i%3 else list(have)
    if i%7==0: choices.append(choices[0])
    if i%3==1: choices.insert(i%len(choices), 'v404')
    try: picks = d.pick_nsps(fam,have,choices)
    except d.BuildError as e: events.append(('missing',str(e)))
    else:
        assert all(b is base and p is have[v] for v,(b,p) in picks.items())
        events.append(('picks',list(picks.items())))
    print(json.dumps(events,default=str))
if installed:
    for op in ('sibling','profile','nup','nup_error','programs','dump','versions','picks'):
        assert calls[op]>=200, calls
"#;

#[test]
#[ignore = "requires the pinned engine and the installed Mac driver"]
fn driver_selection() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let out = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout)?;
        ensure!(
            text.lines().count() == 768,
            "Incomplete {mode} selection trace"
        );
        Ok(text)
    };
    let expected = run("reference")?;
    let actual = run("installed")?;
    for (index, (before, after)) in expected.lines().zip(actual.lines()).enumerate() {
        ensure!(
            before == after,
            "Selection {index} changed\n{before}\n{after}"
        );
    }
    println!("768 synthetic NUP, dump and version selections matched");
    Ok(())
}
