//! Compare ordered reports, profile bytes and marker publication against
//! the pinned driver using synthetic modules, folders and packed images.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
import json, os, sys
from pathlib import Path
from types import SimpleNamespace as NS
from collections import Counter
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack' and args[1][1:] == ['build-reuse']
    if event == 'socket.connect': raise AssertionError(event)
sys.addaudithook(audit)

if installed:
    calls = Counter()
    plan = d._driver_plan
    def trace(stage, **facts):
        if stage == 'reports': calls[facts['op']] += 1
        return plan(stage, **facts)
    d._driver_plan = trace

def event(ev, **kw): events.append((ev, list(kw.items())))
def say(line): events.append(('say', line))
atomic = d.atomic_text
def publish(path, text):
    assert path == table.resolve() and path.read_bytes() == before
    events.append(('publish', text))
    if interrupt: raise KeyboardInterrupt()
    atomic(path, text)

d.PROG, d.say, d.atomic_text = NS(event=event), say, publish
patched = Path('patches')
patched.mkdir()
reloaded = interrupted = unchanged = 0
for i in range(320):
    events = []
    app = (1<<63) + i if i%2 else i
    name = [None, "fixture's", 'test "β"', 'space\nname'][i%4]
    out = [None,Path('test.app'),Path('bundle.APP'),Path('.app'),Path('a b.β.app'),Path('other')][i%6]
    icon = Path('image ü.png') if i%3 else None
    build = Path('scratch')/str(i) if i%5 else None
    d.say_game(app, name, f'{i}.1', f'org.test.{i}', out, icon, build)
    assert events[0][0] == 'game' and events[1][0] == 'say'

    # Same version, alias, retag, mixed and missing rows, plus one or two
    # unknown modules. The ordering of matching version labels matters.
    display = f'β.{i}'
    base = dict(display=display, main='A', sdk='B')
    update = dict(display='2', main='C', sdk='D')
    builds = {'v0':base, 'v1':update, 'v3':dict(update, display='3')}
    case = i%10
    got = [base,base,update,update,dict(base,sdk='D'),dict(base,main='X'),
           dict(main='X',sdk='Y'),{},dict(update,sdk='Y'),dict(main='A')][case]
    reg = NS(id='DUMMY', dir=Path('registered')/'DUMMY', title_id=app+(case in (1,3,6)),
             builds=lambda: builds, words=lambda k: ['main','sdk'])
    directory = Path('profiles')/f'{app:016X}'
    directory.mkdir(parents=True)
    g = NS(id=directory.name, dir=directory, title_id=app, builds=lambda:{'v0':got} if got else {})
    for j, module in enumerate(('main','sdk')):
        mask = (i+17*j)%32
        label = ['plain',"a'b",'a"b', "a'b\"c", 'β\\name', 'a\u200bb', '\x01\u00a0'][i%7]
        rows = ['# comment','unknown\tx','patch\tshort']
        if mask & 1: rows += [f'registered\tabcdefghijk\t{display}\t7', 'registered\txyz\t1.2\t0']
        if mask & 2: rows += ['sdk\tA\t1\tok',f'sdk\t{label}\t2\tok']
        if mask & 4: rows += [f'sdk\t{label}\t-\tmissing']
        if mask & 8: rows += [f'patch\t{label}\t-\twhy {i}', 'patch\tmore\t-\ttoo few']
        if mask & 16: rows += [f'patch\t{label}\t3\tok', 'patch\tmore\t1\tok']
        (patched/f'{module}.match.tsv').write_text('\r\n'.join(rows), encoding='utf-8')
    d.report_fix_coverage(patched, ['sdk','missing','main'], reg)
    d.report_profile_status(g, reg, 'v0', f'reason {i}' if i%17 else False, i%4==1,
                            'Mac app' if i%3 else 'Mac build', patched if i%7 else None)

    # Alternate real folder and virtual image paths. Include equal lengths
    # with names that differ in byte ordering and Path component ordering.
    tree = directory/'tree'
    tree.mkdir()
    kind = (i//2)%12
    marker = {0:'', 1:'a/z', 2:'a'}.get(kind, "sibling's old.bin")
    if kind != 3:
        (tree/'a').mkdir()
        n = 0 if kind == 4 else i%45+1
        (tree/'a/z').write_bytes(bytes(n))
        (tree/'a.txt').write_bytes(bytes(n if kind%2==0 else n+2))
        if kind in (7,8): (tree/"upper's ü").write_bytes(bytes(n+8))
        if i%2 == 0 and kind in (9,10):
            (tree/'link').symlink_to('a/z')
            (tree/'dirlink').symlink_to('a')
            (tree/'broken').symlink_to('missing')
    if i%2:
        image = directory/'RomFS.img'
        d.romfs_image.pack(tree,image)
        rom = d.rfs.Path(image)
    else:
        rom = d.rfs.Path(tree)
    table = directory/'game.tsv'
    rows = [f'title_id\t{app:016X}', '# romfs_marker\tcomment', '', f' romfs_marker \t{marker}', f'custom\t{i}']
    if i%3: rows.append('romfs_marker\tduplicate')
    sep = ['\n','\r','\r\n','\u2028'][i%4]
    before = (sep.join(rows) + (sep if i%7 else '')).encode()
    table.write_bytes(before)
    original = d.gamemod.Game(directory)
    interrupt = i%19 == 5
    inode = table.stat().st_ino
    try:
        returned = d.reconcile_provisional_marker(original,rom)
    except KeyboardInterrupt:
        assert interrupt and table.read_bytes() == before and table.stat().st_ino == inode
        interrupted += 1
        events.append('interrupted')
    else:
        same = original is returned
        assert same == (kind in (0,1,2)) == (inode == table.stat().st_ino)
        assert returned.get('custom') == str(i)
        unchanged += same
        reloaded += not same
        events.append(('result',same,returned.get('romfs_marker')))
    events.append(table.read_bytes().hex())
    print(json.dumps(events))
assert reloaded >= 200 and unchanged > 60 and interrupted > 5
if installed:
    assert all(calls[k] >= 200 for k in ('game','status','fixes','marker','rewrite')), calls
"#;

#[test]
#[ignore = "requires installed Mac driver, packer and module"]
fn driver_reports() -> Result<()> {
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
        ensure!(
            out.lines().count() == 320,
            "Incomplete {mode} report traces"
        );
        Ok(out)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(a == b, "Report trace changed in trial {i}\n{a}\n{b}");
    }
    println!("320 synthetic game, coverage, profile and marker traces matched");
    Ok(())
}
