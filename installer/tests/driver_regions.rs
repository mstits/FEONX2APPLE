//! Exercise the two check stages, including the poll callback, with synthetic
//! logs only. No host, executable, network or title is used.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
from pathlib import Path
from types import SimpleNamespace as NS
import json, shutil, sys
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
import nso_syms, profile_guess
d.pg = profile_guess
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'

def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect', 'os.system'): raise AssertionError(event)
sys.addaudithook(audit)
if installed:
    calls, original = set(), d._driver_plan
    def plan(stage, **facts):
        if stage == 'regions': calls.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = plan

def mark(*items):
    events.append(items)

class Profile:
    def __init__(self, folder):
        self.dir = folder
        self.fields = dict(line.split('\t', 1) for line in self.table('game.tsv').read_text().splitlines()
                           if '\t' in line and not line.startswith('#'))
    def get(self, key, default=None): return self.fields.get(key, default)
    def table(self, name): return self.dir / name

def edit(g, changes, section, edit=None):
    mark('edit', section, list(changes.items()))
    lines = profile.read_text().splitlines()
    if edit: lines = edit(lines)
    for key, (value, why) in changes.items():
        lines = [line for line in lines if not line.startswith(key+'\t')]
        if value is not None: lines.extend(['# '+why, key+'\t'+value])
    profile.write_text('\n'.join(lines)+'\n')
    return type(g)(g.dir)

def boot(host, patched, env, run, log, seconds, done):
    global tick, boots
    boots += 1
    assert boots <= d.HEAP_CHECK_ROUNDS if heap else boots == 1
    assert sorted(p.name for p in run.iterdir()) == ['msl','save','temp']
    assert heap or not table.exists()
    mark('run', host, patched, env, run, log, seconds)
    window = d.HEAP_CHECK_NNMAIN_SECS if heap else d.REGION_CHECK_NNMAIN_SECS
    def poll(after, text):
        global tick
        tick += after
        if text is None: log.unlink(missing_ok=True)
        else: log.write_bytes(text)
        return done()
    mark('poll', poll(1,None), poll(1,b'start'), poll(1,b'[mem] heap '), poll(1,b'SetHeapSize OOM'),
         poll(1,b'\xff>>> nnMain'), poll(window,b'>>> nnMain'), poll(1,None), poll(1,b'other'))
    log.unlink(missing_ok=True)
    if heap:
        text, rc = trials[min(boots-1, len(trials)-1)]
        log.write_bytes(prefix+text.encode()+depth)
        return rc
    if ran is not None: log.write_bytes(ran+depth)
    if rows is not None: table.write_text(rows)
    return code

def clear(path):
    assert path in (work/'tmp/heap_run', work/'tmp/region_run')
    if path.exists(): shutil.rmtree(path)

def cache(g):
    mark('cache', d.heap_checked(g), d.checked_cap(g), d.rewrite_id(patched),
         d.region_checked(g, patched), d.region_checked(g, patched, True))

d.PROG = NS(stage=lambda s:mark('stage',s), set=lambda **k:mark('step',k),
            say=lambda s:mark('warn',s), end=lambda s,**k:mark('end',s,k))
d.time = NS(time=lambda:tick, strftime=lambda fmt:'2000-02-03')
d.hms = lambda secs:f'{secs}s'
d.say, d.set_keys, d.rmtree = lambda line:mark('say',line), edit, clear
d.build_mac_host = lambda repo,host,env,logs,g:mark('build',host,env,g.fields)
d.boot_mac = boot
# Make the real final rename fail in both implementations. Python's
# os.replace hook cannot intercept an in-process Rust file publication.
atomic = d.atomic_text
def interrupt(dest, text):
    assert Path(dest) == profile
    blocked = folder / 'blocked' / profile.name
    blocked.mkdir(parents=True, exist_ok=True)
    before = profile.read_bytes()
    try:
        atomic(blocked, text)
    except IsADirectoryError as error:
        assert Path(error.filename2) == blocked
        assert profile.read_bytes() == before
        assert not list(blocked.parent.glob('.game.tsv.*'))
        raise OSError('fixture interruption') from error
    raise AssertionError('replaced a directory with a file')
d.rfs.source = lambda path: path/'image'
nso_syms.load = lambda p: mark('sdk', p)
nso_syms.defined = lambda _: {'StandardAllocator':(0x1000,4)}
needed = d.pg.stdalloc_cap_needed
def cap(items, alias):
    answer = needed(items, alias)
    mark('cap', alias, answer)
    return answer
d.pg.stdalloc_cap_needed = cap

work, logs, source = Path('synthetic ü'), Path('log'), Path('data')
folder, patched = work/'profile', work/'patched.v1'
profile, table, sdk = folder/'game.tsv', logs/'regions.tsv', source/'ExeFS/sdk'
fixups, rewrite = patched/'main.fixups.tsv', work/'patched.v1.key'
for path in (folder, patched, logs, sdk.parent): path.mkdir(parents=True)
env = dict(UNCHANGED='value', DM_ALIAS_SIZE='old', DM_AOC_DIR='existing', DM_TEMP='old')
before = dict(env)
for heap in (True,False):
    for i in range(256):
        events, tick, boots = [], 100, 0
        d.HEAP_CHECK_NNMAIN_SECS = 1+i%7
        d.REGION_CHECK_NNMAIN_SECS = 2+i%13
        d.HEAP_CHECK_SECS, d.HEAP_CHECK_ROUNDS = 30+i%9, 1+(i//16)%3
        prefix = b'\xff\r\n'+b''.join(f'line {j} ü\r\n'.encode() for j in range(i%31))
        depth = (b'', b'\n[nvn] depth mode near=0\n', b'\n[nvn] depth mode near=-w',
                 b'\n[nvn] depth mode near=-w\n[nvn] depth mode near=0\n\n')[(i//16)%4]
        key = [None, 'short\rsecond', 'ü'*16, f'{i:012x}'+'x'*20][i%4]
        if key is None: rewrite.unlink(missing_ok=True)
        else: rewrite.write_text(key+'\nextra')
        rid = key.splitlines()[0][:12] if key else ''
        alias = [0x118000000, 0xc8000000, 0x50000000][(i//7)%3]
        base = f'mem_alias\t{alias:#x}\nmem_reserve\t0x140000000\nmem_stack\t0x10000000\n'
        base += 'app_pool\t0xcd500000\nsys_resource\t0x3000000\n'
        if i%3 == 2: base += 'depth_mode\tzero\n'
        prior = alias-0x34000000 if i%2 == 0 else 0xa4000000
        base += ['', '# user\nstdalloc_cap\t0x88000000\n',
                 f'# from the address region check: old\nstdalloc_cap\t{prior:#x}\n',
                 '# from the address region check\n# other reason\nstdalloc_cap\t0x40000000\n'][(i//8)%4]
        base += ['', '# heap check: no nnMain within the time limit\n', '# heap check: the host stopped before nnMain (exit 0)\n',
                 '# heap check: heap 2.25 GB\n', '# heap check: old\n# heap check: duplicate\n'][i%5]
        suffix = ', Mac only' if (i//3)%2 else ''
        base += f'# address regions: old (rewrite {rid}{suffix})\n'
        if i%6 == 4: base += '# address regions: older (rewrite other)\n'
        profile.write_text(base.rstrip('\n')+'\n'*(i%4))
        g = Profile(folder)
        cache(g)
        if heap:
            small = ('>>> nnMain\nSetHeapSize OOM: req 0xc9000000 > cap 0x8000000',134)
            large = ('SetHeapSize OOM: req 0x18ce00000',0)
            fits = ('[mem] heap 2.75 GB (heap region 3.00 GB)',None)
            pool = ('[mem] SetHeapSize 0xca > app pool 0xbb less used memory 0x40',0)
            early = ('>>> nninitStartup',-6)
            trials = [[small,fits], [large,small,fits], [small,pool], [small,early], [small,large,small],
                      [large,large], [pool], [early], [('',None)], [('>>> nnMain',0)], [('>>> nnMain',None)],
                      [('>>> nnMain\n[mem] alias region mapped up to +4.26 GB',None)], [fits],
                      [('[mem] heap ... GB\nSetHeapSize OOM',1)], [('[mem] heap invalid',None)],
                      [('>>> nnMain\n'+pool[0],None)]][i%16]
            check, opts = d.heap_check, {}
        else:
            code = [None,0,-6,134][(i//4)%4]
            ran = [b'>>> nnMain',b'foo',None,b'\xff>>> nnMain\n'][(i//5)%4]
            header = ['# alias region 0x1000000000; offsets\n', '# header\n', '# alias region 0x180000000; short\n'][i%3]
            def row(offset, size, via=0, end='-'):
                return f'{offset:#x}\t{size:#x}\tmain+0x10\t0x2000000\t0\t{end}\t{via}\n'
            big = row(0x4000000, 40<<30)
            standard = row(0x4000000, 40<<30, 0x1000)
            rows = [None, header, header+row(0x4000000,0x100000), header+big,
                    header+standard+row(42<<30,0x20000000), header+standard,
                    header+row(0x8000000,3<<30,0,'0xc0000000'),
                    header+standard+row(42<<30,0x40000000)+row(47<<30,0x10000000)][i%8]
            table.write_text('stale')
            if i%5: sdk.touch()
            else: sdk.unlink(missing_ok=True)
            if i%3 == 1: fixups.write_text('# UE_REGION_RET\t0x10\n')
            else: fixups.unlink(missing_ok=True)
            check, opts = d.region_check, dict(mac_only=bool((i//7)%2), aoc=Path('add on') if i%3 else None)
        fail = i in (19, 52, 180, 250)
        if fail: d.atomic_text = interrupt
        try:
            g = check(root, source, patched, work, env, logs, g, **opts)
            assert not fail
        except OSError as e:
            assert fail and str(e) == 'fixture interruption'
            assert not list(folder.glob('.game.tsv.*'))
            mark('interrupted', str(e))
            g = Profile(folder)
        finally:
            d.atomic_text = atomic
        assert env == before and boots
        mark('result', profile.read_text(), g.fields)
        cache(g)
        rewrite.write_text('changed\n')
        cache(g)
        print(json.dumps(events,default=str,sort_keys=True))
if installed:
    assert {'rewrite','cache','setup','poll','heap','invalidate','heap_stamp','region','cap','region_stamp'} <= calls, calls
"#;

#[test]
#[ignore = "requires the installed Mac build driver and packer module"]
fn driver_regions() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let out = String::from_utf8(result.stdout)?;
        ensure!(out.lines().count() == 512, "Incomplete {mode} trace");
        Ok(out)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "Check trial {i} changed\n{before}\n{after}"
        );
    }
    println!("256 heap and 256 address-region traces matched with mocked host calls");
    Ok(())
}
