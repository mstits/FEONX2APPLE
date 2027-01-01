//! Retain RomFS file handling, Python's Shift-JIS codec and external
//! decompression and GLSLC callbacks. Rust returns verified member ranges.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def bhd5_entries(path):",
        "def dcx_bnd4_shaders(",
        r#"def _bnd(mode, data, label, **options):
    try: return _scan_data('bnd', data, mode=mode, label=label, **options)[0]
    except ValueError as e: red(str(e))

def bhd5_entries(path, parts=None):
    idx = path[:-4] + '.bhd5'
    if not path.endswith('.bdt') or not os.path.exists(idx): return None
    with open(idx, 'rb') as f: rows = _bnd('index', f.read(), idx, parts=parts)
    return list(map(tuple, rows)) if parts is None else [tuple(map(tuple, job)) for job in rows]

def bdt_jobs(files, parts=64):
    jobs, taken = [], set()
    for p, r in files:
        batches = bhd5_entries(p, parts)
        if batches is None: continue
        taken.add(p)
        jobs.extend((p, r, batch) for batch in batches)
    return jobs, taken

def undcx(d, label):
    import zlib
    try: info, data = _scan_data('bnd', d, mode='dcx', label=label)
    except ValueError as e: raise zlib.error(str(e)) from None
    if info is None: red(f'{label}: DCX method {d[0x28:0x2c]}: only DFLT and KRAK are known')
    n, stored = info[:2]
    if stored is not None: data = oodle(d[0x4c:0x4c+stored], n)
    actual = len(data) if stored is not None else info[2]
    if actual != n: red(f'{label}: DCX holds {actual:#x} bytes, its header says {n:#x}')
    return data

def _bnd_members(mode, d, label):
    rows, error = _bnd(mode, d, label)
    for start, end, wide, off, n in rows:
        name = d[start:end].decode('utf-16-le' if wide else 'shift-jis', 'replace').replace('\\', '/')
        yield (name if mode == 'bnd4' else name.split('/Source/', 1)[-1]), d[off:off+n]
    if error == 'subsection not found': raise ValueError(error)
    if error: red(error)

def bnd4_members(d, label):
    return _bnd_members('bnd4', d, label)

def bnd3_members(d, label):
    return _bnd_members('bnd3', d, label)

def _cgsb(mode, d, label):
    return [(name, st, d[c:c+nc], d[k:k+nk]) for name, st, c, nc, k, nk in _bnd(mode, d, label)]

def cgsb_shader(d, label):
    return _cgsb('shader', d, label)

def cgsb_scan(d, label):
    return _cgsb('scan', d, label)

"#,
    )?;
    // Keep the original callback loops for .shaderbdle and GLSLC.
    section(
        script,
        "def bnd3_members(d, label):\n    \"\"\"",
        "def bdt_shaders(",
        "",
    )
}
