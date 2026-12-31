//! Compare registrations, output precedence and non-destructive profile adoption.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
from pathlib import Path
from types import SimpleNamespace as Args
import json, os, sys, tempfile
from unittest.mock import Mock
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
g = d.gamemod
d.WORK_DIR = d.BUILD_ROOT = d.PROFILE_OUT = ''
d.say = Mock()
if installed:
    d._profile_plan = Mock(wraps=d._profile_plan)
    assert Path(d._profile_library()._name) == root / 'dm/mac/libfeo_module.dylib'
    def audit(event, args):
        if event == 'subprocess.Popen':
            assert args[1][1:2] != ['profile-lookup']
    sys.addaudithook(audit)

def put(folder, name, tid, marker):
    dst = folder / name
    dst.mkdir(parents=True, exist_ok=True)
    (dst / 'game.tsv').write_text(f'# test\rtitle_id\t 0x{tid:x} \nname\t{marker}\ntitle_id\t0\n')

def contents(folder):
    if not folder.is_dir(): return None
    return sorted((str(item.relative_to(folder)), os.readlink(item) if item.is_symlink()
                  else item.read_text() if item.is_file() else None)
                  for item in folder.rglob('*'))

for i in range(224):
    with tempfile.TemporaryDirectory(dir='.') as temp:
        top = Path(temp).resolve()
        app = 0xF000000000000000 + 17*i
        name = f'{app:016X}'
        source = top / 'input'
        source.mkdir()
        old = source / f'{name}_build' / 'profile'
        build = top / 'build'
        work = top / 'new location'
        extra = top / 'user:supplied'
        custom = top / 'manual'
        g.HERE = top / 'stock'
        if i % 13: build.mkdir()
        if i % 4:
            put(old, name, app, 'old')
            (old / name / 'relative').symlink_to('game.tsv')
            (old / name / 'dangling').symlink_to('missing')
            (old / '.hidden').write_text('extra data')
        if i % 7 == 2: put(work / 'profile', name, app, 'hand-edited')
        if i % 7 == 4: (work / 'profile').mkdir(parents=True)
        if i % 8 == 1: work = old.parent
        if i % 8 == 3 and old.exists() and not work.exists():
            work.mkdir()
            (work / 'profile').symlink_to(old, target_is_directory=True)
        if i % 5: put(g.HERE, name, app if i % 3 else app+1, 'stock')
        put(extra, name, app, 'extra')
        if i % 6 == 2: put(extra, 'aaa', app, 'earlier')
        if i % 6 == 3: put(g.HERE, 'zzz', app, 'alias')
        link = top / 'alias'
        link.symlink_to(old, target_is_directory=True)
        os.environ['DM_GAMES_DIR'] = g.join_games_dir([old,work / 'profile',link,extra,custom])
        os.environ['DM_GAMES_FIRST'] = '1' if i % 2 else ''
        d.PROFILE_OUT = str(custom) if i%11==1 else ''
        args = Args(profile_out=str(custom) if i%5==3 else '', work_dir=str(work) if i%4 else '',
                    build_root=str(build) if i%3 else '')
        def relative(path): return str(path.relative_to(top))
        def lookup():
            if installed: return d._feo_profiles(args, source, app, provider=g)[:2]
            own = d.own_profile_folders(args, source, app)
            return own, g.by_title(app, own)
        before = contents(work / 'profile')
        try:
            own, found = lookup()
        except d.BuildError:
            assert args.build_root and not args.work_dir and not build.exists()
            print(json.dumps([i,'missing root']))
            continue
        assert contents(work / 'profile') == before
        original = contents(old)
        path = d.profile_folder(args,source,app)
        assert contents(old) == original
        if path == work / 'profile' and path.exists() and path.resolve() != old.resolve():
            (path / 'touch').write_text(f'edit-{i}')
            assert d.profile_folder(args,source,app) == path
            assert (path / 'touch').read_text() == f'edit-{i}'
        print(json.dumps([i,sorted(relative(p) for p in own),
                          (relative(found.dir),found.get('name')) if found else None,
                          relative(path),contents(path)]))

# A repeated version replaces the earlier row. Duplicate directory names
# shadow later roots, and two profiles can register the same executable.
d.PROG = Mock()
d.PROFILE_OUT = ''
args = Args(profile_out='', work_dir='', build_root='')
for i in range(224):
    with tempfile.TemporaryDirectory(dir='.') as temp:
        top = Path(temp).resolve()
        g.HERE = top / 'stock'
        extra = top / 'extra'
        source = top / 'build'
        app = 0xF000000000000000 + i
        own = source / f'{app:016X}_build' / 'profile'
        os.environ['DM_GAMES_DIR'] = g.join_games_dir([own,extra])
        os.environ['DM_GAMES_FIRST'] = '1' if i % 2 else ''
        base, upd, other = (f'{400*i+j:032x}' for j in range(3))
        for parent, name, bid in ((own,'ignore',upd), (g.HERE,'abc',base), (extra,'abc',upd),
                                  (extra,'def',other if i % 3 else base)):
            put(parent,name,app+1,name)
            with (parent / name / 'game.tsv').open('a') as f:
                f.write(f'build\tv1\t1.0\tmain={other}\n')
                f.write(f'build\tv1\t1.1\tmain={base}\tmain={bid}\n')
                if i%4==2: f.write(f'build\tv2\t2.0\tmain={bid}\n')
        options = {}
        if installed:
            skip, match, aliases = d._feo_profiles(args,source,app,provider=g)
            assert match is None and aliases is not None
            options['aliases'] = aliases
            g.all_games = Mock(side_effect=AssertionError('rescanned every profile'))
        else:
            skip = d.own_profile_folders(args,source,app)
        versions = [source / 'v0', source / 'v1']
        for version,bid in zip(versions,[base if i%5 else other, upd if i%7 else 'ff'*16]):
            code = version / 'ExeFS'
            code.mkdir(parents=True)
            (code / 'main').write_bytes(bytes(64)+bytes.fromhex(bid))
        fam = dict(extracted=True,base=None,updates=list(enumerate(versions)))
        hit = d.same_build(source,app,fam,None,root,{},skip,**options)
        print(json.dumps([i,None if hit is None else (str(hit[0].dir.relative_to(top)), *hit[1:])]))

if installed:
    assert d._profile_plan.call_count >= 600
    args = Args(profile_out='', work_dir='', build_root='')
    d.PROFILE_OUT = ''
    fake = Mock()
    fake.by_title.return_value = object()
    skip, obj, aliases = d._feo_profiles(args, Path.cwd(), app, provider=fake)
    assert fake.by_title.call_args.args == (app, skip) and obj is fake.by_title.return_value
    # A bad source must not leave a partial tree at the final destination.
    old = Path.cwd() / f'{app:016X}_build/profile'
    put(old, name, app, 'saved')
    os.mkfifo(old / 'pipe')
    args.work_dir = str(Path.cwd() / 'work')
    for folder in (Path.cwd() / 'work', old / 'nested'):
        args.work_dir = str(folder)
        try: d.profile_folder(args, Path.cwd(), app)
        except d.BuildError: pass
        else: raise AssertionError('unsafe profile migration')
        assert not (folder / 'profile').exists()
    assert (old / name / 'game.tsv').is_file()
"#;

#[test]
#[ignore = "requires the installed Mac runtime and pinned reference"]
fn profile_lookup() -> Result<()> {
    let harness = Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let probe = |mode: &str| -> Result<Vec<u8>> {
        let temp = tempfile::tempdir()?;
        let out = harness.command(temp.path(), CASES, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        ensure!(
            out.stdout.iter().filter(|&&b| b == b'\n').count() == 448,
            "Incomplete {mode} profile checks"
        );
        Ok(out.stdout)
    };
    ensure!(
        probe("reference")? == probe("installed")?,
        "Registration or migration changed"
    );
    println!("224 registration and profile migration cases plus 224 alias lookups passed");
    Ok(())
}
