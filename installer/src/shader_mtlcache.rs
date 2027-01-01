//! Bind the cache to the existing Store/Remote connection and Python compiler
//! and split callbacks. Opaque source, reflection and library buffers are
//! borrowed for one in-process call. No compiled library is JSON-encoded.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt_abi(abi: &mut String) -> Result<()> {
    let marker = "    return transform\n";
    ensure!(
        abi.matches(marker).count() == 1,
        "Missing shader worker return"
    );
    let at = abi.find(marker).context("Missing shader worker")?;
    abi.insert_str(at, r#"    lib.feo_shader_mtlcache.argtypes = buf + (ctypes.POINTER(ctypes.c_char_p), ctypes.POINTER(size), size)
    lib.feo_shader_mtlcache.restype = ctypes.c_void_p

    def mtlcache(action, buffers, **fields):
        request = json.dumps((action, fields), ensure_ascii=False, allow_nan=False, separators=(',', ':')).encode()
        data = tuple(map(bytes, buffers))
        n = len(data)
        raw = lib.feo_shader_mtlcache(request, len(request), (ctypes.c_char_p * n)(*data), (size * n)(*map(len, data)), n)
        if not raw: raise RuntimeError('Rust Metal cache operation failed')
        try:
            ok, result = json.loads(ctypes.string_at(raw))
        finally:
            lib.feo_shader_free(raw)
        if not ok: raise ValueError(result)
        return result

    transform.mtlcache = mtlcache

"#);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("import os, re, sys, json, shutil,")
        .context("Missing Metal cache imports")?;
    ensure!(
        script.matches("class Cache:").count() == 1
            && script.contains("FORMAT = b'dmsh_mtlcache 2'")
            && script.contains("def compile_split(self, target, msl, libs, split):")
            && script.contains("def fill(self, mac_dir, ios_dir=None, targets=None):"),
        "Unexpected Metal cache revision"
    );
    script.truncate(start);
    script.push_str(r#"import collections, json, os, re, subprocess, sys, threading
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..', 'tools'))
import romfs, shader_cache, shader_lib

def _cache(action, **fields):
    return _feo_shader('mtlcache', action, **fields)

def _result(value):
    if isinstance(value, dict) and 'errno' in value:
        raise OSError(value['errno'], os.strerror(value['errno']), value['path'])
    return value

_format, _pattern, STAMPS = _cache('layout')
FORMAT, OUTPUT = _format.encode(), re.compile(_pattern)

def cut_from_unit(stem, names):
    return _cache('cut', stem=stem, names=list(names))

def clone(src, dst):
    _result(_cache('clone', src=os.fsdecode(src), path=os.fsdecode(dst)))

def compiler_id(sdk):
    metal, linker, version, build = (subprocess.run(cmd, capture_output=True, text=True).stdout
        for cmd in _cache('commands', sdk=sdk))
    return drop_host_lines(metal + linker) + version + build

def drop_host_lines(version_text):
    return _cache('drop_host_lines', version=version_text)

def _read(path):
    with romfs.open(path, 'rb') as f: return f.read()

def _reflection(d, stem):
    try: return _read(os.path.join(d, stem + '.json'))
    except (OSError, ValueError): return b''

class Cache:
    def __init__(self, store, targets, work):
        self.store, self.targets, self.work = store, targets, work
        self.ident = {t: bytes.fromhex(_cache('identity', record=rec, compiler=compiler_id(sdk)))
                      for t, (sdk, rec, _) in targets.items()}
        self.stats, self.lock = collections.Counter(), threading.Lock()

    def path(self, target, src):
        return _feo_shader.mtlcache('paths', (self.ident[target], src), target=target, count=1)[0]

    def _paths(self, target, msl, count):
        return _result(_feo_shader.mtlcache('paths', (self.ident[target],), target=target, count=count, source=os.fsdecode(msl)))

    def with_compiler(self, target, refl):
        return dict(refl, chain_metal=self.targets[target][1], chain_compiler=self.ident[target].hex())

    def count(self, what, n=1):
        with self.lock: self.stats[what] += n

    def _compile(self, target, msl, lib):
        air = os.path.join(self.work, f'mtlcache-{target}-{os.getpid()}-{threading.get_ident()}.air')
        try: self.targets[target][2](msl, air, lib)
        finally:
            if os.path.exists(air): os.unlink(air)

    def compile(self, target, msl, lib):
        path, = self._paths(target, msl, 1)
        if self.store.to_file(path, lib):
            self.count((target, 'reused'))
            return
        tmp = f'{lib}.tmp-{os.getpid()}-{threading.get_ident()}'
        self._compile(target, msl, tmp)
        os.replace(tmp, lib)
        self.store.put_file(path, lib)
        self.count((target, 'compiled'))

    def compile_split(self, target, msl, libs, split):
        paths = self._paths(target, msl, len(libs))
        pieces = []
        for path in paths:
            data = self.store.get(path)
            if data is None: break
            pieces.append(data)
        reused = len(pieces) == len(paths)
        if not reused:
            whole = f'{libs[0]}.tmp-{os.getpid()}-{threading.get_ident()}'
            try:
                self._compile(target, msl, whole)
                with open(whole, 'rb') as f: pieces = split(f.read())
            finally:
                if os.path.exists(whole): os.unlink(whole)
        if libs:
            _result(_feo_shader.mtlcache('write', pieces, paths=list(map(os.fsdecode, libs))))
        if not reused:
            with self.store.batch():
                for path, lib in zip(paths, libs): self.store.put_file(path, lib)
        self.count((target, 'reused' if reused else 'compiled'))

    def _check(self, target, d, stems, mac_dir):
        stems, rows = list(stems), []
        for start in range(0, len(stems), 128):
            batch = stems[start:start+128]
            result = _feo_shader.mtlcache('inspect', (_reflection(d, s) for s in batch), stems=batch,
                                          record=self.targets[target][1], compiler=self.ident[target].hex())
            if isinstance(result, str): return set(), result
            rows.extend(result)
        samples = _cache('samples', rows=rows, target=target, mac=mac_dir, work=os.fsdecode(self.work))
        for stem, msl, local, tmp in samples:
            if local:
                source = _read(msl)
                with open(local, 'wb') as out: out.write(source)
            try: self._compile(target, local or msl, tmp)
            except subprocess.CalledProcessError: return set(), _feo_shader.mtlcache('compare', (), stem=stem)
            finally:
                if local: os.unlink(local)
            expected = _read(os.path.join(d, stem + '.metallib'))
            why = _result(_feo_shader.mtlcache('compare', (expected,), stem=stem, path=tmp))
            os.unlink(tmp)
            if why: return set(), why
        return {s for s, _ in rows}, None

    def fill(self, mac_dir, ios_dir=None, targets=None):
        mac = str(shader_lib.view(mac_dir))
        folders = {'mac': mac, 'ios': ios_dir and str(shader_lib.view(ios_dir))}
        if not romfs.os.path.isdir(mac): return []
        try: stamps = json.loads(self.store.get(STAMPS) or b'{}')
        except ValueError: stamps = {}
        names = romfs.os.listdir(mac)
        available = [(t, self.ident[t].hex(), os.path.realpath(d), None if d == mac else romfs.os.listdir(d))
                     for t, d in folders.items() if (targets is None or t in targets) and t in self.targets
                     and d and romfs.os.path.isdir(d)]
        checks = []
        for t, key, have in _cache('candidates', mac=names, targets=available, stamps=stamps):
            eligible, why = self._check(t, folders[t], have, mac)
            checks.append((t, folders[t], list(eligible), why))
            stamps[key] = len(have)
        jobs, notes = _cache('transfers', checks=checks)
        added = collections.Counter()
        for stem, ts in jobs:
            src = _read(os.path.join(mac, stem + '.metal'))
            for t in ts:
                path = self.path(t, src)
                if not self.store.has(path):
                    self.store.put(path, _read(os.path.join(folders[t], stem + '.metallib')))
                    added[t] += 1
        for t, d, eligible, why in checks:
            if eligible and not why:
                self.count((t, 'filled'), added[t])
                notes.append(f'Metal cache: {added[t]} {t} libraries added from {d} ({len(eligible)} there)')
        self.store.put(STAMPS, json.dumps(stamps, indent=1).encode())
        return notes

    def summary(self):
        return _cache('summary', stats=[(t, self.stats[t,'reused'], self.stats[t,'compiled'], self.stats[t,'filled']) for t in self.targets])
"#);
    Ok(())
}
