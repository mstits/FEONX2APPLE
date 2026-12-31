//! Compare complete image bytes, cache inputs, exception boundaries and
//! publication ordering on synthetic RomFS trees. No subprocesses in probes.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import ctypes, hashlib, json, os, shutil, sys, tempfile
from pathlib import Path
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d

symbols = set()
def audit(name, args):
    if name in ('subprocess.Popen','socket.connect'): raise AssertionError(name)
    if name == 'ctypes.dlsym' and args[1].startswith('feo_driver_romfs'):
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
        symbols.add(args[1])
sys.addaudithook(audit)

def put(base, name, data):
    p = base / name
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_bytes(data)

def fingerprint(*args):
    if len(args) == 3:
        assert args[2][0] == 'files'
        events.append(('inputs', args[1], [p.name for p in args[2][1]]))
    return d.tool_inputs.fingerprint(*args)

def produce(src, dest):
    assert src == source
    events.append('overlay')
    if issue == 5: raise KeyboardInterrupt()
    if issue != 6:
        put(dest, d.TRINITY_SCRIPT, b'script\0'+payload)
        put(dest, d.TRINITY_DESCRIPTOR, payload)

def clone(src, dest):
    events.append('clone')
    assert src == source and dest.parent.parent == game and dest.name == dst.name
    shutil.copy2(src, dest)
    if issue == 1: raise KeyboardInterrupt()
    if issue == 2:
        st = os.stat(src)
        os.utime(src, ns=(st.st_atime_ns, st.st_mtime_ns - 1000000))

replace, atomic = os.replace, d.atomic_text
def publish(src, dest):
    if dest == dst:
        events.append('publishing')
        assert Path(src).parent.parent == game
        if issue == 3: raise KeyboardInterrupt()
    replace(src, dest)

def stamp_file(path, text):
    events.append('stamp')
    if issue == 4: raise KeyboardInterrupt()
    atomic(path,text)

d.fingerprint = fingerprint
d.pack_dump.clone = clone
d.atomic_text = stamp_file
d.say = lambda message:events.append(message)
os.replace = publish

def run():
    try:
        path = d.packed_romfs(repo, game, app, profile_dir=alias, trinity_overlay=produce if overlay else None,
                              source=source if explicit else None)
        events.append(('returned',path.name))
        assert isinstance(path, d.rfs.Path)
        if path == dst: d.rfs.Image(path)
    except KeyboardInterrupt: events.append('interrupt')
    except d.BuildError as error:
        assert issue == 2 and str(error) == f'RomFS changed while preparing game defaults: {source}', error
        events.append('changed')
    assert all(not p.name.startswith(('romfs-defaults-', 'trinity-steps-', '.RomFS.defaults.key.')) for p in game.iterdir())
    assert Path(source).read_bytes() == original

published = interrupted = reused = 0
for i in range(256):
    with tempfile.TemporaryDirectory(dir='.') as work:
        repo = Path(work)
        app = (1<<63) + i
        game, alias, own = repo/'game', repo/'matched', repo/'dm/games'/f'{app:016X}'
        tree = repo/'plain'
        payload = bytes([i,0,255-i]) * (1 + i%43)
        explicit = i%3==1
        events = []
        # Empty and populated directories interleaved in breadth-first order.
        for j in range(i%8): (tree/f'folder {j}/empty').mkdir(parents=True)
        put(tree,'unmodified',payload)
        put(tree,'data/old', b'original')
        put(tree,'data/cfg.ini', b'[Video]\r\nLimit = 30 # sample\r\n')
        if i%9==2: put(tree, 'data/new', b'keep existing')
        if i%3==0:
            put(tree,'commandline.txt',payload)
            put(tree,'bin/gameconf.cfg',b'cfg')
            if i%15!=0: put(tree,'content/content0/shaderswitch2.cache', b'cache')
            if i%21==0: put(tree,'bin/commandline.txt', b'native')
        overlay = i%4 in (1,2)
        if overlay:
            put(tree,'arc/data.trpfs',b'archive')
            put(tree,'arc/data.trpfd',b'stock')
            if i%13==1: put(tree,'config/trinity_config/data.trowc', b'config')
            if i%11==0: put(tree,d.TRINITY_SCRIPT,b'existing')
            if i%5==0: put(tree,'script/lua/bin/other', b'other')
        if i%8!=0:
            path = (own if i&1 else alias)/'romfs_defaults'
            put(path,'data/new',payload)
            put(path,'data/old',b'ignored')
            put(path,'data.txt',b'prefix')
            put(path,'root '+str(i), b'')
            if i%23==1: put(path,'absent/ignored',b'x')
            if i%27==0: put(path,'bin/commandline.txt', b'profile')
        if i%4==3: put(alias/'romfs_defaults','ignored', b'x')
        if i%5 in (1,2,3):
            target = own if i%5!=2 else alias
            before = 99 if i%19==1 else 30
            put(target,'ini_defaults.tsv',f'# comment\r\n\ndata/cfg.ini\r\n[Video] Limit\t{before}\t{i+40}\r\n'.encode())
            if target == own: put(alias,'feral_defaults.tsv', b'ignored')
        dst, stamp = game/'RomFS.defaults.img', game/'RomFS.defaults.key'
        game.mkdir()
        src = game/('input.img' if explicit else 'RomFS.img')
        d.romfs_image.pack(tree,src)
        original = src.read_bytes()
        source = d.rfs.Path(src)
        issue = (i//3)%7 if i%3==1 else 0
        dst.write_bytes(b'prior image')
        stamp.write_text('prior key\n')
        run()
        if 'interrupt' in events or 'changed' in events:
            interrupted += 1
            assert stamp.read_text() == 'prior key\n'
            if issue != 4: assert dst.read_bytes() == b'prior image'
            else: assert dst.read_bytes() != b'prior image'
            issue = 0
            run()
        if events[-1] == ('returned', dst.name):
            published += 1
            before = d.romfs_image.file_identity(dst)
            n = len(events)
            run()
            assert 'clone' not in events[n:] and 'overlay' not in events[n:]
            assert d.romfs_image.file_identity(dst) == before
            reused += 1
            if i%7 == 2:
                stamp.write_text('stale\n')
                n = len(events)
                issue = 0
                run()
                assert 'clone' in events[n:]
        print(json.dumps([events, hashlib.sha256(dst.read_bytes()).hexdigest()]))
assert published >= 150 and reused >= 150 and interrupted >= 30, (published,reused,interrupted)
if installed:
    assert symbols == {'feo_driver_romfs', 'feo_driver_romfs_free'}, symbols
    lib = d._driver_library()
    assert not lib.feo_driver_romfs(None, None, 0)
    assert not lib.feo_driver_romfs(b'{}', None, 1)
    lib.feo_driver_romfs_free(None)
    for request in (b'bad', b'{}', b'{"stage":"write"}'):
        raw = lib.feo_driver_romfs(request, None, 0)
        try: assert raw and not json.loads(ctypes.string_at(raw))[0]
        finally: lib.feo_driver_romfs_free(raw)
"#;

#[test]
#[ignore = "requires installed Mac driver and packer module"]
fn driver_romfs() -> Result<()> {
    let h = Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = h.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let output = String::from_utf8(result.stdout)?;
        ensure!(output.lines().count() == 256, "Missing {mode} RomFS trials");
        Ok(output)
    };
    let before = run("reference")?;
    let after = run("installed")?;
    for (i, (a, b)) in before.lines().zip(after.lines()).enumerate() {
        ensure!(a == b, "RomFS defaults changed in trial {i}\n{a}\n{b}");
    }
    println!("256 synthetic RomFS defaults, publication and cache comparisons matched");
    Ok(())
}
