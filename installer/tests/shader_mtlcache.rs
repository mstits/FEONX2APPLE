//! Compare synthetic source reuse, split transactions and earlier-build import
//! with the pin. Both entry points use the same disposable work directory.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: usize = 224;
const TRIALS: &str = r#"
import contextlib, hashlib, json, os, shutil, subprocess, sys
from pathlib import Path
from unittest.mock import patch
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_mtlcache as m
assert Path(m.__file__) == tools / 'dmsh_mtlcache.py'
installed = sys.argv[2] == 'installed'
if installed:
    seen = set()
    bridge = m._feo_shader
    def audit(stage, action, **fields):
        assert stage == 'mtlcache'
        seen.add(action)
        return bridge(stage, action, **fields)
    def binary(action, data, **fields):
        seen.add(action)
        return bridge.mtlcache(action, data, **fields)
    audit.mtlcache = binary
    m._feo_shader = audit

def digest(b): return hashlib.sha256(b).hexdigest()
def fingerprint(v): return digest(json.dumps(v, sort_keys=True, ensure_ascii=False).encode())

class Store(m.shader_cache._Files):
    def __init__(self):
        self.data = {}
        self.calls = []
    def get(self, key):
        self.calls.append(('get', key))
        return self.data.get(key)
    def has(self, key):
        self.calls.append(('has', key))
        return key in self.data
    def put(self, key, data, when=None):
        self.calls.append(('put', key, digest(data)))
        self.data[key] = data
    @contextlib.contextmanager
    def batch(self):
        self.calls.append('begin')
        yield
        self.calls.append('end')

def compile_for(t, trace):
    def compile(msl, air, lib):
        src = Path(msl).read_bytes()
        trace.append((t, Path(msl).name, digest(src)))
        Path(air).write_bytes(b'air')
        if src.startswith(b'fail'):
            if src.startswith(b'fail-part'): Path(lib).write_bytes(b'partial')
            raise subprocess.CalledProcessError(5, ['metal'])
        Path(lib).write_bytes(t.encode() + b'\x00' + src)
    return compile

def identity(i, work):
    trace, commands = [], []
    targets = {}
    for t in (('ios', 'mac') if i % 2 else ('mac', 'ios')):
        if t == 'ios' and i % 13 == 0 or t == 'mac' and i % 17 == 1 and i % 13 != 0: continue
        targets[t] = (t+'-sdk', f'flags {t} \0 ß {i}', compile_for(t, trace))
    def probe(cmd, **kwargs):
        commands.append(cmd)
        assert kwargs == {'capture_output': True, 'text': True}
        out = {'metal': f'InstalledDir: /fake/{i}\nmetal {i}\nTarget: a\r\n',
               'metallib': f'AIR-LLD {i}\n Target: keep\nInstalledDir: ignore',
               '--show-sdk-version': f'{cmd[2]}\n', '--show-sdk-build-version': f'{i}.0\n'}[cmd[3]]
        return subprocess.CompletedProcess(cmd, i % 5, out, 'ignored')
    store = Store()
    with patch.object(m.subprocess, 'run', side_effect=probe):
        c = m.Cache(store, targets, work)
    raw = f' Target: {i}\nTarget:x\nInstalledDir: x\ninstalledDir: y\ntext Target: {i}\nTarget: z'
    return c, trace, [commands, m.drop_host_lines(raw), m.FORMAT.hex(), m.STAMPS,
                      {t:v.hex() for t,v in c.ident.items()}, c.summary()]

def split_cases(i, c, work):
    t = next(iter(c.targets))
    msl, single = work/'λ.metal', work/'test.metallib'
    src = bytes(range(256))[:i+1] + b'\0\xff' + i.to_bytes(4, 'little')
    if not i: src = b''
    msl.write_bytes(src)
    for _ in range(2):
        c.compile(t, msl, single)
        assert single.read_bytes() == t.encode() + b'\0' + src
        single.unlink()
    m.clone(msl, single)
    m.clone(msl, single)
    assert single.read_bytes() == src
    src += b'split'
    msl.write_bytes(src)
    count = 1 + i % 6
    libs = [str(work/f'{p}.metallib') for p in range(count)]
    def split(data): return [data[p::count] for p in range(count)]
    def forbidden(data): raise AssertionError('unexpected extra compile')
    c.compile_split(t, msl, libs, split)
    want = [Path(p).read_bytes() for p in libs]
    base = c.path(t, src)
    keys = [base] + [base[:-9] + '_x' + (str(j) if j > 1 else '') + '.metallib' for j in range(1,count)]
    # Force a hole after an arbitrary number of hits. A stale destination
    # cannot satisfy that miss. The subsequent lookup must reuse every part.
    del c.store.data[keys[i % count]]
    for p in libs: Path(p).write_bytes(b'stale')
    c.compile_split(t, msl, libs, split)
    for p in libs: Path(p).unlink()
    c.compile_split(t, msl, libs, forbidden)
    assert [Path(p).read_bytes() for p in libs] == want
    errors = []
    for failure in range(3):
        msl.write_bytes([b'wrong count',b'bad split',b'fail-part'][failure])
        def refuse(data):
            if failure: raise ValueError('bad library')
            return [data]*(i % count)
        try: c.compile_split(t, msl, libs, refuse)
        except (ValueError, subprocess.CalledProcessError) as err:
            errors.append((type(err).__name__, str(err)))
        else: raise AssertionError('missing split or compiler error')
        assert [Path(p).read_bytes() for p in libs] == want
    if i % 19 == 0:
        msl.write_bytes(src)
        before = c.stats.copy()
        for op in (lambda: c.compile_split(t, msl, [str(work/'absent'/'out'), *libs[1:]], forbidden),
                   lambda: c.compile(t, work/'missing', single), lambda: m.clone(work/'absent', single)):
            try: op()
            except OSError as err: errors.append((type(err).__name__, err.errno))
            else: raise AssertionError('missing file error')
        assert c.stats == before and single.read_bytes() == src[:-5]
    assert not list(work.glob('*.tmp-*')) and not list(work.glob('*.air'))
    return base, list(map(digest,want)), errors, c.summary()

def import_cases(i, c, work):
    mac, ios = work/'old mac', work/'old ios'
    files = {'mac':{},'ios':{}}
    stems = [f'{(i+1)*1000+n:016x}_b' for n in range(137 if i in (0, 115) else 9)]
    reason = i % 14
    for n, s in enumerate(stems):
        src = f'source {i}:{n if n != 7 else 3} λ'.encode() + b'\0'
        if reason == 6 and n == 1: src = b'fail'
        files['mac'][s + '.metal'] = src
        for t in c.targets:
            old = files[t]
            rec = c.with_compiler(t, {'stage': ('vs','ps',None)[n%3], 'chain_metal': 'superseded'})
            if n == 2 and i % 3: rec['chain_metal_cut'] = [True]
            lib = t.encode() + b'\0' + src
            if reason == 5 and n == 0 and t == 'mac': lib += b'wrong'
            if n == len(stems)-1:
                if reason == 1: rec.pop('chain_metal')
                if reason == 2: rec['chain_metal'] = 'other flags'
                if reason == 3: rec.pop('chain_compiler')
                if reason == 4: rec['chain_compiler'] = 'earlier compiler'
                if reason == 9: rec.update(chain_metal_cut=True, chain_compiler='other')
            old[s + '.metallib'] = lib
            old[s + '.json'] = json.dumps(rec).encode()
            if n == 4 and i % 4:
                old[s+'xfpvd'[i%5]+'.metallib'] = b'side'
            if n == 6 and i%3 == 1: del old[s+'.metallib']
            if n == 3 and i%5 == 0: c.store.data[c.path(t,src)] = b'present'
            if n == 0 and reason == 7: del old[s+'.json']
            if n == 3 and reason == 8: old[s+'.json'] = b'{bad'
    files['mac']['._'+stems[0]+'.metal'] = b'apple double'
    files['mac']['DEADBEEFDEADBEEF_b.metal'] = b'wrong case'
    files['mac']['DEADBEEFDEADBEEF_b.metallib'] = b'wrong case'
    cuts = [m.cut_from_unit(stems[4], set(v)) for v in files.values()]
    for j, (target, path) in enumerate([('mac',mac), ('ios',ios)]):
        if not files[target]: continue
        if i & (1 << j) or i % 3 or len(stems) > 100:
            m.shader_lib.write(files[target], str(path)+'.img')
        else:
            path.mkdir()
            for name, data in files[target].items(): (path/name).write_bytes(data)
    if i % 6 == 0: c.store.data[m.STAMPS] = b'{broken'
    allowed = [None, {'mac'}, {'ios'}, set(), {'mac','ios'}][i%5]
    result = [cuts, c.fill(work/'absent'), c.fill(mac, ios, targets=allowed),
              c.fill(mac, ios), c.fill(mac, ios), c.summary()]
    assert not list(work.glob('mtlcache-*'))
    return result

for i in range(int(sys.argv[3])):
    work = Path(f'cache {i}')
    work.mkdir()
    c, trace, baseline = identity(i, work)
    split = split_cases(i, c, work)
    imported = import_cases(i, c, work)
    result = [i, fingerprint(baseline), split, imported, sorted(c.stats.items()),
              fingerprint(trace), fingerprint(c.store.calls),
              fingerprint({k:digest(v) for k,v in c.store.data.items()})]
    print(json.dumps(result, separators=(',',':')))
    shutil.rmtree(work)
if installed:
    assert {'paths','commands','drop_host_lines','identity','clone','write','inspect',
            'cut','candidates','samples','compare','transfers','summary'} <= seen, seen
"#;

#[test]
#[ignore = "requires the pinned engine and installed Metal cache adapter"]
fn shader_mtlcache() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-mtlcache", "dm/gfx/tools/dmsh_mtlcache.py"),
    ])?;
    let work = tempfile::tempdir()?;
    let run = |mode| -> Result<String> {
        let result = harness
            .command(work.path(), TRIALS, mode)?
            .arg(CASES.to_string())
            .output()?;
        ensure!(
            result.status.success(),
            "{mode} Metal cache: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == CASES && installed.lines().count() == CASES,
        "Incomplete Metal cache tests"
    );
    for (i, (want, got)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(want, got, "Metal cache mismatch at trial {i}");
    }
    println!(
        "{CASES} compiler identities, binary source reuses, split transactions and earlier-build imports matched"
    );
    Ok(())
}
