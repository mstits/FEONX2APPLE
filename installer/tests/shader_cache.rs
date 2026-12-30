//! Exercise cleanup on synthetic shader stores, including the backwards-compatible
//! Metal compilation links. No player cache, shader compiler or game is involved.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: usize = 208;

// Run the two drivers in separate interpreters. Their SQLite files can differ
// physically. Compare the file inventory and each name, timestamp and payload
// through the same pinned cache reader, including files moved to obsolete/.
const TRIALS: &str = r#"
import fcntl, hashlib, json, os, sqlite3, sys
from pathlib import Path
from tempfile import TemporaryDirectory

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as driver
assert Path(driver.__file__) == root / 'scripts/build_ipa_from_nsp.py'
driver.BUILD_STARTED = '2026-02-01 000000'
calls = []
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['shader-cache']:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls.append(args[1][2])
sys.addaudithook(audit)

def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path

def store(path, rows, *, legacy=False):
    if legacy:
        # Existing v1 stores keep raw payloads in place. The reader supplies
        # entry and its normal cache settings when opening the legacy file.
        c = sqlite3.connect(path, autocommit=True)
        c.execute('create table blob(id integer primary key, hash blob unique not null, data blob not null)')
        c.close()
    db = driver.shader_cache.Store(path)
    try:
        with db.batch():
            for name, payload, mtime in rows:
                db.put(name, payload, mtime)
    finally:
        db.close()

def contents(path):
    # Validate before the upstream Store gets a chance to repair a bad file.
    with sqlite3.connect(path.as_uri() + '?mode=ro', uri=True, autocommit=True) as c:
        assert c.execute('pragma quick_check').fetchall() == [('ok',)]
        assert not c.execute('select id from blob where id not in (select blob from entry)').fetchall()
        entries = c.execute('select name,mtime from entry order by name').fetchall()
        fields = [row[1] for row in c.execute('pragma table_info(blob)')]
    c.close()
    db = driver.shader_cache.Store(path)
    try:
        return fields, [(name, stamp, hashlib.sha256(db.get(name)).hexdigest()) for name, stamp in entries]
    finally:
        db.close()

def trial(work, i):
    sh = work / 'shader'
    cache = sh / 'cache'
    chain = f'{0xcafebabe0000 + i:012x}'
    old = f'{i + 1:012x}'
    other = f'{0xefffffff0000 + i:012x}'
    live = cache / f'b-{chain}'
    old_db, current = f'cas-{old}.db', f'cas-{chain}.db'
    log = []
    driver.say = log.append
    write(sh / f'mac-b-{chain}.key', b'current')
    write(live / 'inputs.tsv', b'inputs\tfixture\n')
    write(live / 's_b.metallib', b'compiled')
    write(sh / 'notes.txt', b'keep')
    write(cache / 'cas-custom.db', b'unrelated')
    write(cache / f'b-{old}.img.part.bak', b'keep')
    write(cache / f'b-{old[:-1]}', b'short')
    write(cache / f'b-{other.upper()}.img', b'uppercase')
    write(cache / f'b-{other}.key', b'wrong location')
    if i & 1: write(cache / f'b-{old}' / 'sub/old.metallib', b'A' * (i+1))
    if i & 2: write(sh / f'mac-b-{old}.key', b'old key')
    if i & 4: write(cache / f'b-{other}.img', b'old image')
    if i & 8: write(cache / f'b-{old}.img.part', b'incomplete')
    if i & 16: write(cache / f'b-{chain}.img.part', b'left over')
    if i & 32: write(sh / f'mac-b-{other}.key', b'other key')
    if i & 64: write(cache / f'b-{other}', b'not a directory')
    if i & 128: (cache / f'b-{old}.img').mkdir()

    digest = [f'{i * 19 + k:064x}' for k in range(9)]
    since = 1700000000 + i
    if i % 7:
        listed = ([digest[0], digest[0], digest[2]] if i % 5 else [])
        usage = write(live / '_b_cas.txt', '\t\n'.join(listed).encode())
        os.utime(usage, (since, since))
    if i % 3 == 1:
        assert driver.shader_lib.pack(live)
        os.utime(live.with_suffix('.img'), (since, since))

    shared = b'reused compile'
    if i % 11:
        rows = [('index/test', b'metadata', since), ('variant/test', shared, since)]
        for j, key in enumerate(digest[:4+i%6] + ['not-a-digest', 'A'*64, '1'*63]):
            prefix = f'shader/{key}/mac/'
            rows.append((prefix+'a.metal', b'A'*(i+j+1), since-90))
            rows.append((prefix+'a.metallib', shared, since + (j%4)-2))
        if i % 4: rows.append(('metallib/mac/present', b'current metal', since))
        store(cache / current, rows, legacy=i % 6 == 0)
    if i % 3:
        store(cache / old_db, [('metallib/mac/old', b'old metal', since-7),
                               ('metallib/mac/adopted', shared, since-8),
                               ('metallib/ios/old', b'old shared generation', since-9)], legacy=i % 5 == 1)
    if i % 4 != 1:
        store(cache / 'cas.db', [('metallib/mac/legacy', b'legacy', since-10),
                                 ('metallib/ios/legacy', b'older', since-11)], legacy=i % 2 == 0)

    calls.clear()
    gone = driver.prune_stale_chains(sh, chain)
    count = driver.prune_shader_cache(sh, chain)
    if installed: assert set(calls) == {'libraries', 'entries'}, (i, calls)
    if i % 16 == 0:
        assert driver.prune_stale_chains(sh, chain) == []
        assert driver.prune_shader_cache(sh, chain) == 0
    assert not any('[RED]' in line for line in log), (i, log)
    # Reopening a live WAL database can retire its own temporary sidecars.
    # Inspect the directory tree only once all database handles are closed.
    databases = {p: contents(p) for p in work.rglob('*.db')
                 if p.name in (current, old_db, 'cas.db')}
    paths = {}
    for p in sorted(work.rglob('*')):
        rel = p.relative_to(work).as_posix()
        if p.is_dir(): paths[rel] = None
        elif p in databases: paths[rel] = databases[p]
        else: paths[rel] = hashlib.sha256(p.read_bytes()).hexdigest()
    print(json.dumps([gone, count, log, paths], sort_keys=True))

for i in range(int(sys.argv[3])):
    with TemporaryDirectory(dir=Path.cwd(), prefix='cache trial ') as tmp:
        trial(Path(tmp), i)

if installed:
    for case in ('cache', 'library', 'destination', 'existing', 'store', 'unrelated', 'mobile',
                 'usage', 'corrupt', 'blocked', 'hardlink', 'short', 'image', 'lease', 'foreign'):
        with TemporaryDirectory(dir=Path.cwd()) as tmp:
            rootdir = Path(tmp)
            sh = rootdir / ('other' if case == 'unrelated' else 'shader')
            cache = sh / 'cache'
            outside = rootdir / 'unrelated'
            outside.mkdir()
            old, chain = 'b-123456789abc', 'fedcba987654'
            target = cache / old
            dest = rootdir / 'obsolete' / (driver.BUILD_STARTED+' build') / 'shader/cache' / old
            sh.mkdir()
            if case == 'cache': cache.symlink_to(outside)
            else: cache.mkdir()
            if case == 'library': target.symlink_to(outside)
            if case == 'destination': (rootdir / 'obsolete').symlink_to(outside)
            if case == 'existing': write(dest / 'preserve', b'previous')
            if case == 'mobile': target = sh / 'ios' / old
            if case in ('usage', 'corrupt', 'blocked', 'short', 'image', 'lease', 'foreign'):
                db = cache / f'cas-{chain}.db'
                usage = cache / f'b-{chain}/_b_cas.txt'
                if case == 'usage':
                    usage.parent.mkdir()
                    usage.symlink_to(write(outside / 'foreign list', b''))
                elif case == 'short':
                    write(usage, b'0'*64+b'\n'+b'a'*63)
                elif case == 'image':
                    # The usage list is the only file after the root descriptor.
                    # Set the damaged flag on it without changing the payload.
                    write(usage, b'')
                    assert driver.shader_lib.pack(usage.parent)
                    image = usage.parent.with_suffix('.img')
                    data = bytearray(image.read_bytes())
                    _, index, _, count = driver.rfs.HEAD.unpack_from(data)
                    assert count == 2
                    data[index + 2*driver.rfs.ENT.size - 1] = 1
                    image.write_bytes(data)
                elif case != 'lease':
                    write(usage, b'')
                if case in ('foreign', 'corrupt'):
                    if case == 'corrupt':
                        write(db, b'preserve malformed database')
                    else:
                        c = sqlite3.connect(db)
                        c.execute('create table notes(text text)')
                        c.close()
                    before = db.read_bytes()
                    assert driver.prune_shader_cache(sh, chain) == 0
                    assert db.read_bytes() == before
                    continue
                store(db, [('shader/'+'a'*64+'/m.metal', b'keep', 1)])
                before = contents(db)
                if case == 'blocked':
                    writer = sqlite3.connect(db)
                    writer.execute('begin immediate')
                    try:
                        assert driver.prune_shader_cache(sh, chain) == 0
                    finally:
                        writer.close()
                elif case == 'lease':
                    older = cache / 'cas.db'
                    store(older, [('metallib/mac/test', b'leased', 1)])
                    with (cache / 'cas.db.lock').open('a') as lease:
                        fcntl.flock(lease, fcntl.LOCK_SH)
                        assert driver.prune_shader_cache(sh, chain) == 0
                        assert older.is_file() and os.path.samefile(cache / 'cas.db.lock', lease.fileno())
                else:
                    assert driver.prune_shader_cache(sh, chain) == 0
                assert contents(db) == before
            elif case == 'store':
                path = outside / 'db'
                write(cache / f'b-{chain}/_b_cas.txt', b'')
                store(path, [('shader/'+'a'*64+'/m.metal', b'protected', 1)])
                (cache / f'cas-{chain}.db').symlink_to(path)
                before = path.read_bytes()
                assert driver.prune_shader_cache(sh, chain) == 0
                assert path.read_bytes() == before
            elif case == 'hardlink':
                marker = write(outside / 'other', b'keep')
                alias = cache / f'{old}.img'
                alias.hardlink_to(marker)
                assert driver.prune_stale_chains(sh, chain) == []
                assert alias.samefile(marker)
            else:
                marker = write(target / 'preserve', b'keep')
                assert driver.prune_stale_chains(sh, chain) == []
                assert marker.read_bytes() == b'keep'
                if case == 'existing': assert (dest / 'preserve').read_bytes() == b'previous'
                if case == 'destination': assert not list(outside.iterdir())
                if case == 'library': assert target.is_symlink()
"#;

fn compare(harness: &Harness, phase: &str) -> Result<String> {
    let scratch = tempfile::tempdir()?;
    let out = harness
        .command(scratch.path(), TRIALS, phase)?
        .arg(CASES.to_string())
        .output()?;
    ensure!(
        out.status.success(),
        "{phase} cache checks failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the verified Mac runtime and pinned shader cache reader"]
fn shader_cache() -> Result<()> {
    let harness = Harness::load(&[])?;
    let expected = compare(&harness, "reference")?;
    let actual = compare(&harness, "installed")?;
    ensure!(
        actual.lines().count() == CASES && expected.lines().count() == CASES,
        "Incomplete cache trials"
    );
    for (i, (left, right)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(left, right, "Shader cache comparison {i}");
    }
    println!(
        "{CASES} library and cache comparisons passed, including packed lists, generations and shared Metal blobs"
    );
    Ok(())
}
