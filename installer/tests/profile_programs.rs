//! Compare sibling selection and RomFS placement with the pinned driver.
//! The scanner receives synthetic, already-open program inventories.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, os, subprocess, sys
from collections import Counter
from pathlib import Path

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = Counter()
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] == 'profile-programs'
        calls[args[1][2]] += 1
sys.addaudithook(audit)

# Exercise both consumers of the same request. The scanner must use the
# direct bridge and the standalone packer must still understand each input.
lookups = Counter()
if installed:
    original = d._driver_plan
    def direct(stage, **facts):
        result = original(stage, **facts)
        if stage == 'selection' and facts['op'] == 'profile':
            mode = facts['mode']
            lookups[mode] += 1
            proc = subprocess.run([root/'dm/mac/feo-pack','profile-programs',mode],
                                  input=json.dumps(facts['query']), capture_output=True, text=True)
            assert proc.returncode == 0, proc.stderr
            assert json.loads(proc.stdout) == result, (mode, result, proc.stdout)
        return result
    d._driver_plan = direct

stock = Path('stock')
extra = Path('extra: ü')
other = Path('other')
for folder in (stock, extra, other): folder.mkdir()
d.gamemod.HERE = stock
load = d.gamemod.load

class Synthetic:
    def __init__(self, path):
        self.path, self.application = path, a
    def close(self): pass

def select(n, program=None):
    slot = 1 if program is None else program
    n.siblings = {k:(v,None,{}) for k,v in ids.items() if k != slot}
    return ids[slot], Path(f'p{slot}'), {}, {}

d.pack_nup.Game, d.pack_nup.scan = Synthetic, select
# Supply the same inventory through the reference scanner's separate
# methods and the installed scanner's single batched call.
d.pack_dump.scan = lambda path: (a, {}, {})
d.pack_dump.programs = lambda path: dirs
d.pack_dump.program_id = lambda path: dump_ids[int(path.parents[1].name[1:])]
d.pack_dump.identities = lambda *args: (a, a)
d.pack_dump.inventory = lambda path: (a, {}, {}, None, a, dirs, dump_ids)
def run(inventory):
    try:
        pid, family = inventory()
        return (pid, family['base'], family.get('under'), family.get('sibling_romfs'),
                sorted(family['nup'].apart) if 'nup' in family else None)
    except d.BuildError as e:
        return str(e)

def write(folder, pid, data):
    profile = folder / f'{pid:016X}'
    profile.mkdir()
    (profile / 'game.tsv').write_bytes(data.encode())

for i in range(224):
    a = (0xFF00ABCDEF000000 if i % 2 else 0x0100ABCDEF000000) + (i << 12)
    b, c = a+1, a+3
    ids = {3:c,0:a,1:b}
    dirs = {k:Path(f'p{k}') for k in [1,0]}
    if i % 9 == 0: dirs[3] = Path('p3')
    dump_ids = {k:ids[k] for k in dirs}
    parent = [f'{a:016x}',f'{b:016X}',f'{c:016X}',f'{a:016X}0','bad',''][i%6]
    programs = f'1={b:016x} 3={c:016X} 1={b:016X} 4=123 𝟞={a:016X}'
    newline = ['\n','\r','\r\n','\u2028'][i%4]
    body = newline.join([' # ignored',f' name \t sample {i} \t entry ', f'program_of\t{parent}', 'name\tlater',
                         'program_of\tFFFFFFFFFFFFFFFF',f'programs\t{programs}'])
    write(stock, a, f'programs\t1={b:016X}\n')
    if i%7: write(stock, b, body)
    if i%5: write(extra, b, f'program_of\t{a:016X}\nname\textra\n')
    if i%11: write(other, b, 'name\tother\n')
    write(stock, c, f'program_of\t{a:016X}')
    os.environ['DM_GAMES_DIR'] = [str(extra),json.dumps([str(extra),str(other)]),'other:stock',''][i%4]
    os.environ['DM_GAMES_FIRST'] = ['', '1', '0'][i%3]
    d.gamemod.load = load
    if i%17 == 0:
        def custom(name):
            if name == f'{b:016X}': return {'program_of':f'{a:016X}', 'programs':None, 'name':'live'}
            raise SystemExit('unregistered')
        d.gamemod.load = custom
    program = [None,None,1,0][(i//4)%4]
    want = [None,None,a,b,c][(i//8)%5]
    packed = [None,a,b,c][(i//2)%4]
    nup = run(lambda: d.scan_nup([Path('synthetic')], want, program, packed))
    dump = run(lambda: d.scan_dump(Path('dump'), want, 'v0', program, packed))
    values = [d.profile_key(b, 'name'), d.profile_program_of(b), sorted(d.profile_programs(b))]
    g = {'programs': programs if i%5 else 17}
    raw = d.profile_programs(g)
    members = sorted(raw)
    raw.clear()
    assert sorted(d.profile_programs(g)) == members
    print(json.dumps([nup,dump,values,members],default=str))
if installed:
    assert calls == lookups, (calls, lookups)
    for op in ('nup','dump','key','parent'): assert calls[op] == 224, calls
    assert calls['members'] >= 224
"#;

fn check(harness: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} program inventory failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac build driver"]
fn profile_programs() -> Result<()> {
    let harness = Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let reference = check(&harness, "reference")?;
    let installed = check(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 224 && installed.lines().count() == 224,
        "Incomplete program inventory"
    );
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(expected, actual, "Program inventory mismatch {i}");
    }
    println!(
        "224 direct profile, NUP sibling and dump placement decisions matched the pinned driver"
    );
    Ok(())
}
