//! Keep mounted file access and the existing Oodle callback in the worker.
//! Index, expansion and BSHD readers use the shared binary shader ABI.
use crate::shader_split::section;
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def _idrk_header_valid(",
        "def idrk_shaders(",
        r#"def _kt_data(d, op, **options):
    try: return _scan_data('indexed', d, op='kt.'+op, **options)
    except ValueError as e:
        if str(e).startswith('zlib: '): raise zlib.error(str(e)[6:]) from None
        raise

def _idrk_header_valid(d, o):
    return _kt_data(d, 'valid', start=o)[0]

def _idrk_next_boundary(d, o):
    return _kt_data(d, 'boundary', start=o)[0]

def idrk_entries(d, start=0, end=None, *, shaders=False):
    rows, _ = _kt_data(d, 'entries', start=start, end=end, shaders=shaders)
    yield from map(tuple, rows)

def idrk_jobs(files, heads, parts=16, min_size=256 << 20):
    from romfs import mmap
    jobs, paths = [], set()
    for p, r in files:
        if heads[p] not in (IDRK, PDRK) or os.path.getsize(p) < min_size: continue
        with open(p, 'rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as d:
            cuts, _ = _kt_data(d, 'shards', parts=parts)
        if cuts: paths.add(p)
        jobs.extend((p, r, (IDRK, a, b)) for a, b in cuts)
    return jobs, paths

def idrk_data(d, a, b, flags, head=None):
    return _kt_data(d, 'payload', start=a, end=b, flags=flags, head=head)[1]

"#,
    )?;
    section(
        script,
        "        for a, b, flags in idrk_entries(d, start, end):",
        "            entry = glslc_shaders(idrk_data(",
        "        for a, b, flags in idrk_entries(d, start, end, shaders=True):\n",
    )?;
    section(
        script,
        "def ktgl_lnk_shaders(",
        "SLCT_MAGIC = ",
        r#"def ktgl_lnk_shaders(path, label):
    return _ktgl_members(path, label, 'lnk')

def ktgl_databin_shaders(path, label):
    return _ktgl_members(path, label, 'databin')

def _ktgl_members(path, label, kind):
    from romfs import mmap
    found = []
    with open(path, 'rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
        (rows, error), _ = _kt_data(data, kind, label=label)
        for i, at, n, raw, compressed in rows:
            where = f'{label}#{i}'
            if not compressed: body = data[at:at+n]
            elif kind == 'lnk': body = ktgl_lnk_inflate(data, at, n, raw, where)
            else:
                with memoryview(data)[at:at+n] as member:
                    try: _, body = _kt_data(member, 'tdpack', label=where, size=raw)
                    except ValueError as e: red(str(e))
            if GLSLC_MAGIC in body: found.extend(glslc_shaders(body, where))
        if error:
            if error.startswith('zlib: '): raise zlib.error(error[6:])
            red(error)
    return found

"#,
    )?;
    section(
        script,
        "with mvgl.Archive(path) as a:",
        "                wide = a.wide",
        r#"with mvgl.Archive(path, shaders=True) as a:
                entries = [(nm, *info) for nm, info in sorted(a.files.items())]
"#,
    )?;
    section(
        script,
        "try: package = lspk.package(p)",
        "        except (ValueError, OSError, struct.error)",
        "try: package = lspk.package(p, shaders=True)\n",
    )?;
    section(
        script,
        "found.append((p, r, [e for e in entries if e[0].lower().endswith('.bshd')]))",
        "    jobs, step = errors,",
        "found.append((p, r, entries))\n",
    )
}

pub(crate) fn mvgl(script: &mut String) -> Result<()> {
    section(
        script,
        "MATCH = [",
        "    def close(self):",
        r#"from romfs import mmap
from decomp import _scan_data

def doboz(b):
    try: return _scan_data('indexed', b, op='mv.doboz')[1]
    except ValueError as e:
        if str(e) == 'index out of range': raise IndexError(str(e)) from None
        raise

def read_entry(f, off, n, cn, wide=False):
    f.seek(off); b = f.read(cn)
    if len(b) != cn: raise ValueError('truncated MVGL entry (%#x of %#x bytes)' % (len(b), cn))
    if cn == n: return b
    if cn > n: raise ValueError('MVGL entry stored length %#x exceeds length %#x' % (cn, n))
    return _scan_data('indexed', b, op='mv.lz4', size=n)[1] if wide else doboz(b)

class Archive:
    def __init__(self, path, *, shaders=False):
        self.f = open(path, 'rb')
        try:
            if not self.f.seek(0, os.SEEK_END): raise ValueError('%s: not an MVGL archive' % path)
            self.f.seek(0)
            with mmap.mmap(self.f.fileno(), 0, access=mmap.ACCESS_READ) as d:
                meta, _ = _scan_data('indexed', d, op='mv.index', label=str(path), shaders=shaders)
            self.wide, self.start, self.size, rows = meta
            self.files = {name: (off, n, cn) for name, off, n, cn in rows}
        except BaseException:
            self.f.close()
            raise

"#,
    )
}

pub(crate) fn lspk(script: &mut String) -> Result<()> {
    let at = script
        .find("def _range(")
        .context("Missing LSPK table reader")?;
    script.truncate(at);
    script.push_str(r#"from decomp import _scan_data

def _decode(data, size, method, what):
    return _scan_data('indexed', data, op='ls.decode', size=size, method=method, label=what)[1]

def package(path, *, shaders=False):
    with open(path, 'rb') as f:
        size = f.seek(0, 2)
        f.seek(max(0, size - 40))
        footer, _ = _scan_data('indexed', f.read(40), op='ls.footer', size=size, label=str(path))
        if footer is None: return None
        offset, stored, parts = footer
        f.seek(offset)
        data = f.read(stored)
    stem, ext = os.path.splitext(path)
    paths = [path] + [f'{stem}_{i}{ext}' for i in range(1, parts)]
    lengths = [offset] + [os.path.getsize(p) for p in paths[1:]]
    rows, _ = _scan_data('indexed', data, op='ls.table', lengths=lengths, label=str(path), shaders=shaders)
    return paths, [(name, paths[part], at, n, raw, method) for name, part, at, n, raw, method in rows]

def read(entry):
    name, path, offset, size, raw, method = entry
    if size > MAX_MEMBER: raise ValueError(f'{name}: stored size exceeds {MAX_MEMBER} bytes')
    with open(path, 'rb') as f: f.seek(offset); data = f.read(size)
    if len(data) != size: raise ValueError(f'{name}: truncated LSPK member')
    return _decode(data, raw, method, name)

def bshd_sections(data, label):
    rows, body = _scan_data('indexed', data, op='ls.bshd', label=str(label))
    return [(stage, body[a:b]) for stage, a, b in rows]
"#);
    Ok(())
}

pub(crate) fn ttdat(script: &mut String) -> Result<()> {
    let at = script
        .find("def name_hash(")
        .context("Missing CC4 index reader")?;
    script.truncate(at);
    script.push_str(
        r#"from decomp import _scan_data

def name_hash(name, kind=-13):
    return _scan_data('indexed', b'', op='tt.hash', label=name, layout=kind)[0]

def entries(path):
    with open(path, 'rb') as f:
        header = index_header(f)
        if header is None: return None
        offset, length, _ = header
        f.seek(offset)
        data = f.read(length)
    if len(data) != length: raise ValueError(f'{path}: truncated CC4 index')
    rows, _ = _scan_data('indexed', data, op='tt.index', offset=offset, label=str(path))
    return list(map(tuple, rows))

def _inflate_dflt(data, size, name):
    return _scan_data('indexed', data, op='tt.dflt', size=size, label=name)[1]

def _inflate_rfpk(data, size, name):
    return _scan_data('indexed', data, op='tt.rfpk', size=size, label=name)[1]

def read(f, entry, decode):
    name, offset, stored, size = entry
    f.seek(offset); tag = f.read(4); f.seek(offset)
    if tag not in (b'OODL', b'DFLT', b'RFPK'):
        if stored != size: raise ValueError(f'{name}: unsupported TT Games compression {tag!r}')
        data = f.read(size)
        if len(data) != size: raise ValueError(f'{name}: truncated stored member')
        return data
    data = f.read(stored)
    calls, out = _scan_data('indexed', data, op='tt.read', label=name, stored=stored, size=size)
    if not calls: return out
    out = bytearray()
    for at, n, raw in calls:
        chunk = data[at:at+n]
        if n != raw: chunk = decode(chunk, raw)
        if len(chunk) != raw: raise ValueError(f'{name}: Oodle returned the wrong length')
        out.extend(chunk)
    return bytes(out)
"#,
    );
    Ok(())
}
