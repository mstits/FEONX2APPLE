//! Synthetic extraction callbacks and plain DMROMFS1 fixtures. Compare
//! published bytes, cache behavior, callback order and failure states.
mod support;
use anyhow::{Result, ensure};
use std::{fs, path::Path};

const CASES: usize = 224;
const PROBE: &str = r#"
import hashlib, json, os, shutil, sys
from pathlib import Path
from types import SimpleNamespace
root = Path(sys.argv[1])
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
installed = sys.argv[2] == 'installed'
workers = []
planning = []
if installed:
    original = d._driver_plan
    def plan(stage, **facts):
        if stage == "splitops": planning.append(facts["op"])
        return original(stage, **facts)
    d._driver_plan = plan
def audit(event, args):
    if event != 'subprocess.Popen': return
    if args[1][1:2] == ['driver-lib']:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        workers.append(1)
    assert args[1][1:2] != ['shader-rows'], 'unexpected second worker for table reconciliation'
sys.addaudithook(audit)
def put(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path
def sha(data): return hashlib.sha256(data).hexdigest()
def record(*fields): events.append(fields)
class Progress:
    def set(self, **kw): record('set', kw)
    def stage(self, name, **kw): record('stage', name, kw)
    def end(self, note): record('end', note)
d.PROG = Progress()
d.pg = SimpleNamespace(MAGICS=[])
d.say = lambda line: record('say', line.replace('the IPA goes without them','the app goes without them'))
d.nxb_note = lambda line: record('experimental', line)
d.unknown_headers = lambda files, limit, media: [f'unknown-{i}'] if i&16 else []

def image(folder, path, files):
    for name, content in files.items(): put(folder/name,content)
    d.romfs_image.pack(folder,path)
    return path

def upgrade(w, i):
    game = w/'version'
    game.mkdir()
    mask = 'System/RegionLangMask.txt'
    address = 'System/AddressTable'
    table = (address if i & 32 else 'System/HeapSize') + f'/new{i}'
    variant = (i // 2) % 16
    keep = bool(i & 1)
    if keep:
        base = {mask: bytes(i), address+'/old': b'primary'}
        addon = {'System/AocUpgradeVersion.txt': b'v', table:b'new'}
        expected = {mask:base[mask]}
        if variant == 1: del base[mask]
        if variant == 2: del base[address+'/old']
        if variant == 3: base[table] = b'already present'
        if variant == 4: base['System/AocUpgradeVersion.txt'] = b'merged'
    else:
        base = {'System/Version.txt': b'v', '.nrr/nested/sub.nrr': b'ignored',
                '.nrr/other': b'ignored', ".nrr/z'x.nrr": bytes([i]), f'.nrr/a{i}.nrr': b'a'*(i+1)}
        addon = {'System/AoCUpgradeVersion.txt': b'upgrade'}
        expected = {k:v for k,v in base.items() if k.endswith('.nrr') and k.count('/') == 1}
        if variant == 1: del base['System/Version.txt']
        if variant == 2:
            for name in expected: del base[name]
            base.update({mask:b'mask',address+'/old':b'present'})
            addon.update({'System/AocUpgradeVersion.txt':b'upgrade',table:b'new'})
        if variant == 3: base['Model/TexH.sbyml'] = b'merged'
        if variant == 4: base.update(addon)
    if variant == 5: addon = {'other': b'ignored'}
    dlc = image(w/'addons', w/'add.img', addon)
    src = image(w/'base', game/'RomFS.img', base)
    if variant == 6:
        src.unlink()
        if i&32: (game/'RomFS').mkdir()
    if variant == 7: src.write_bytes(b'not an image')
    prog = game/d.pack_nup.PROGRAMS/'0.img'
    mark = prog.with_name('0.img.staged')
    pending = game/'RomFS.upgrade_stub.pending'
    if variant == 12: put(prog.with_suffix('.img.part'), b'interrupted')
    app = (i+1 if variant != 9 else 0) | 0x0100000000000000
    roots = [] if variant == 10 else [w/'absent', dlc if i&64 else w/'addons']
    interrupted = installed and (variant == 11 or (variant == 8 and i&32))
    if interrupted:
        # Fail the final stamp after the first clone is already visible.
        # The pinned driver has no recovery for this window.
        mark.mkdir(parents=True)
        try: d.stage_upgrade_split(game,app,roots)
        except d.BuildError: pass
        else: raise AssertionError('stamp collision must fail')
        mark.rmdir()
        assert pending.is_file() and prog.read_bytes() == src.read_bytes()
        first = d.romfs_image.file_identity(prog)
        if variant == 8:
            # A native image replaced our pending clone. Keep it intact.
            prog.rename(w/'displaced.img')
        elif i&64:
            # A changed input still invalidates the interrupted clone.
            st = src.stat()
            os.utime(src, ns=(st.st_atime_ns, st.st_mtime_ns + 2000000000))
    if variant == 8: put(prog,b'native')
    result = d.stage_upgrade_split(game,app,roots)
    if variant == 6 and not i&32 and not installed:
        # Intentional exception: the pinned driver returns a bare Path
        # here, which cannot be unpacked by the main build pipeline.
        assert result == d.rfs.source(game)
        result = (None,False)
    stub, selected = result
    record('layout',result)
    if variant == 8: assert prog.read_bytes() == b'native' and not mark.exists()
    if 1 <= variant < 11:
        assert result == (None,False), (i,result)
        return
    assert stub and selected == keep
    stub = Path(stub)
    if interrupted:
        assert (d.romfs_image.file_identity(prog) != first) == bool(i&64)
        assert not pending.exists()
    key = stub.with_suffix('.key')
    def verify():
        assert prog.read_bytes() == src.read_bytes()
        assert not prog.with_name('0.img.part').exists()
        file_id, fp = d.romfs_image.file_identity, d.tool_inputs.fingerprint
        assert mark.read_text() == fp(file_id(src),file_id(prog))+'\n'
        tag = 'upgrade-stub-v2' if keep else 'upgrade-stub-v1'
        inputs = fp(tag, file_id(src), [(n,sha(expected[n])) for n in sorted(expected)])
        assert key.read_text() == fp(inputs,file_id(stub))+'\n', (i,key)
        record('stub',sha(stub.read_bytes()))
        return list(map(file_id, [prog,stub,mark,key]))
    before = verify()
    assert d.stage_upgrade_split(game,app,roots) == result and before == verify()
    if variant in (13,14,15):
        (prog if variant==13 else stub if variant==14 else key).write_bytes(b'tampered')
        assert d.stage_upgrade_split(game,app,roots) == result
        after = verify()
        record('replaced', [a != b for a,b in zip(before,after)])

names = d.tool_inputs.SPLIT_GENERATED_TABLES
def profile(folder):
    folder.mkdir(exist_ok=True)
    return SimpleNamespace(id=f'{i:016x}',dir=folder,table=folder.joinpath,words=lambda *a:['main'],
                           values=lambda *a:[],get=lambda k,v:v)
def tables(i, new):
    rows = [f'a.bin\t0\tvertex\tv\t/source{i}\n',f'v\tfact-{i}\n','v\tp\n','v\tp\n','v\tg\n']
    if new and mode in (2,3,4):
        source = {2:'/aoc/1/optional',3:'/new',4:'/changed'}[mode]
        rows[0] += f'b.bin\t1\tcompute\tx\t{source}\n'
        rows[1] += 'x\tmore\n'
    return [('# generated\n' if new else '# registered\r\n')+line for line in rows]
def derive(kind):
    record('derive',kind)
    return profile(w/'derived')
def host():
    record('decoder')
    return dict(DM_OODLE_HOST=str(w/'host'),DM_OODLE_MODULES='fixture')
def build(tmp):
    put(tmp/'pkg'/'shader.bin',bytes([i,0,255]))
    for name,data in zip(names,tables(i,True)): (tmp/'tables'/name).write_text(data)
    report = f'shaders: {1234567+i} (test)\nshaders: 0 (ignored)'
    if mode == 3: report += '\nunity compute source: ["x", "/new"]'
    if mode in (6,10): report = 'shaders: 0 (test)'
    if mode == 9: report = 'shaders: 000123 (test)'
    if mode == 11: report = 'no totals'
    if mode in (5,8,10,11): report += f'\r[RED] {i+1} file(s) could not be read: synthetic\r[RED] 2 file(s) could not be read'
    return report
def experimental(roms, mains, tmp, names, logs, g):
    record('nxb',roms,mains,tmp,names)
    return build(tmp) if mode==1 else None
d.nxb_split = experimental
def run(cmd, log, env, on_line):
    tmp = pkg.with_name(pkg.name+'.partial')
    manifest = tmp/'glslc_play.json'
    record('run',cmd,log,env,manifest.read_text() if manifest.is_file() else None)
    for line in ('progress: 2/3', 'progress: -4/5', f'progress: 5/{i+8}'): on_line(line)
    if mode == 7: raise d.BuildError('extractor failed')
    log.write_bytes(b'\xff\r\n'+build(tmp).encode())
d.run = run
d.scan_mod_shaders = lambda *a,**kw: 'def' if i&16 else None
def base(repo, roms, mains, g, **kw):
    if mode == 13: raise FileNotFoundError('synthetic missing capture')
    return [i,kw['provisional'],kw['write_tables']],siblings,play
d.tool_inputs.split_base_inputs = base
key_fn = d.tool_inputs.split_input_key
d.tool_inputs.split_input_key = lambda *a,**kw: None if mode==12 else key_fn(*a,**kw)
for i in range(int(sys.argv[3])):
    events, mode = [i], i%16
    w = Path(f'fixture {i}, "漢" 😄')
    w.mkdir()
    upgrade(w, i)
    before_workers, before_plans = len(workers), len(planning)
    pkg, logs = w/'shader/pkg.v2', w/'logs'
    logs.mkdir()
    put(pkg/'prior',b'old package')
    for suffix in ('key','outputs.key','split.json','dlc.key','compute.key'):
        put(pkg.with_name(pkg.name+'.'+suffix), b'stale')
    g = profile(w/'profile')
    for j,(name,data) in enumerate(zip(names,tables(i,False))):
        if j<3 or i & (1<<(j+1)): g.table(name).write_text(data)
    env = {}
    plain = mode in (0,1)
    if i%7==0 and not plain: env['DM_NRO_DIR']='nro'
    if mode==14: env['DM_UE_SHADERS']='capture'
    if mode==15: put(w/'a/glslc_capture/.captured.glslc',b'plain')
    os.environ['DM_EXPERIMENTAL_BUILDER'] = str(int(i%3==0))
    siblings = [w/'s,1.img'] if i%5==0 and not plain else []
    play = [w/'play/a',w/'play/b'] if i&32 and not plain else []
    mods = [w/'mod1',w/'mod2'] if i%3 and not plain else []
    dlc = [w/'add1',w/'add2'] if i%4==2 else []
    roms = [w/'a/RomFS',w/'b/RomFS']
    mains = [w/'a/main',w/'b/main']
    d.ALLOW_DAMAGED = mode in (8,10)
    provisional = mode==11 or (mode>11 and bool(i&16))
    decoder = host if not plain and i&64 else None
    put(w/'host',b'host')
    if mode in (2,3,4):
        dlc_cb, compute_cb = lambda:derive('dlc'), lambda:derive('compute')
    else:
        dlc_cb = compute_cb = None
    for repeat in range(2):
        try:
            result = d.split_shaders('python',Path('repo'),roms,mains,pkg,env,logs,g,provisional,decoder,
                                     dlc,dlc_cb,compute_cb,play,True if mode==9 else None,mods)
            record('return',result)
        except d.BuildError as e:
            record('error',str(e))
            break
        if mode==9 and not repeat: (pkg/'shader.bin').write_bytes(b'changed')
    if installed:
        assert len(workers) == before_workers, 'unexpected split subprocess'
        assert len(planning) > before_plans, 'split planner did not run'
    for path in sorted(p for folder in (pkg.parent,g.dir,w/'derived') for p in folder.rglob('*') if p.is_file()):
        data = path.read_bytes()
        if path.name.endswith(('.dlc.key','.compute.key')) and data!=b'stale':
            # The first line binds the respective driver's own source.
            proof, data = data.split(b'\n',1)
            assert len(proof)==64 and int(proof,16)>=0
        record(path,sha(data))
    print(json.dumps(events,default=str,sort_keys=True))
    shutil.rmtree(w)
assert (len(workers) >= int(sys.argv[3])) if installed else not workers
"#;

fn probe(h: &support::Harness, dir: &Path, mode: &str) -> Result<String> {
    let work = dir.join(mode);
    fs::create_dir(&work)?;
    let output = h
        .command(&work, PROBE, mode)?
        .arg(CASES.to_string())
        .output()?;
    ensure!(
        output.status.success(),
        "{mode} split probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    ensure!(
        text.lines().count() == CASES,
        "Incomplete {mode} split trials"
    );
    Ok(text)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust shader driver"]
fn driver_split() -> Result<()> {
    let h = support::Harness::load(&[])?;
    let dir = tempfile::tempdir()?;
    let expected = probe(&h, dir.path(), "reference")?;
    let actual = probe(&h, dir.path(), "installed")?;
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Driver split case {i}");
    }
    println!(
        "{CASES} split and upgrade comparisons passed, including the missing RomFS fix and interrupted publication checks"
    );
    Ok(())
}
