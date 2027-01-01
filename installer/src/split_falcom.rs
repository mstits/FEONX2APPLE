//! Preserve RomFS-aware I/O and recursive scan callbacks while Rust reads
//! Falcom and Shift directories and probes compressed Shift members.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def falcom_pkg(d):",
        "def falcom_pka_jobs(files, parts=64):",
        r#"def _falcom(mode, d, label, **options):
    try: return _scan_data('falcom', d, mode=mode, label=label, **options)
    except ValueError as e: red(str(e))

def _falcom_map(path, read):
    from romfs import mmap
    with open(path, 'rb') as f:
        if not f.seek(0, 2): return read(b'')
        with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as d: return read(d)

def falcom_pkg(d):
    rows, _ = _falcom('pkg', d, '')
    if rows is not None: return list(map(tuple, rows))

def _falcom_scan(entries, label, out):
    other = collections.Counter()
    for name, raw, usz, fl in entries:
        here = f'{label}/{name}'
        m = falcom_decompress(raw, usz, fl, here)
        if m is None: other[fl] += 1; continue
        before = len(out)
        scan_blob(m, here, out)
        if len(out) == before and m[:4] == GLSLC_MAGIC: out.extend(glslc_shaders(m, here, need=False))
    if other:
        print(f'[WARN] {label}: {sum(other.values())} entries not read, their storage flags (' +
              ', '.join(f'{f:#x} × {n}' for f, n in sorted(other.items())) +
              ') are not ones this reader knows (0 = stored, 1 = LZ4, 0x10 = zstd)', flush=True)

def falcom_pkg_shaders(d, entries, label, out):
    raw = ((name, d[off:off+csz], usz, fl) for name, usz, csz, off, fl in entries
           if csz and not name.lower().endswith(FALCOM_SKIP_EXT))
    _falcom_scan(raw, label, out)

def falcom_pka_index(path, label):
    rows, _ = _falcom_map(path, lambda d: _falcom('pka', d, label))
    return list(map(tuple, rows))

"#,
    )?;
    section(
        script,
        "def falcom_pka_shaders(path, rel, entries, out):",
        "SHIFT_PKH = ",
        r#"def falcom_pka_shaders(path, rel, entries, out):
    def members(f):
        for pkg, name, off, csz, usz, fl in entries:
            f.seek(off)
            raw = f.read(csz)
            if len(raw) != csz: red(f'/{rel}/{pkg}/{name}: short read ({len(raw):#x} of {csz:#x} bytes)')
            yield f'{pkg}/{name}', raw, usz, fl
    with open(path, 'rb') as f: _falcom_scan(members(f), '/' + rel, out)

"#,
    )?;
    section(
        script,
        "SHIFT_PKH_SKIP = ",
        "def shift_pkh_jobs(files, heads, parts=64):",
        r#"
def shift_pkh_index(pkh_path, pk_path, label):
    with open(pkh_path, 'rb') as f: index = f.read()
    try: size = os.path.getsize(pk_path)
    except OSError:
        _falcom('pkh', index, label)
        raise
    return list(map(tuple, _falcom('pkh', index, label, size=size)[0]))

"#,
    )?;
    section(
        script,
        "def shift_pkh_shaders(path, rel, entries, out):",
        "TFXO = ",
        r#"def shift_pkh_shaders(path, rel, entries, out):
    def scan(d):
        for entry in entries:
            row, data = _falcom('shift', d, '/' + rel, entry=entry)
            if row is not None:
                name, at, size = row
                scan_blob(data or d[at:at+size], name, out)
    _falcom_map(path, scan)

"#,
    )
}
