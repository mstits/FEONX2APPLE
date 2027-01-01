//! Keep file access on the splitter's RomFS layer, including mounted images.
//! All archive offsets, decompression and program selection live in Rust.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def nlg_dict(d, label):",
        "BHD5, DCX, BND3, BND4, CGSB = ",
        r#"NLG4_DICT, NLG4_PATCH = b'\x04\x04', b'\x04\x05'

def _nlg(mode, data, label='', **fields):
    try: return _scan_data('nlg', data, mode=mode, label=label, **fields)
    except ValueError as e: red(str(e))

def nlg_dict(d, label):
    (compressed, records, chunks, names), _ = _nlg('dict', d, label)
    return compressed, list(map(tuple, records)), list(map(tuple, chunks)), names

def _nlg_rows(mode, d, label, out, **options):
    (rows, error), data = _nlg(mode, d, label, **options)
    for row in rows:
        if len(row) == 3:
            name, start, length = row
            scan_blob(data[start:start+length], name, out)
        else:
            name, st, c, nc, k, nk = row
            out.append((name, st, data[c:c+nc], data[k:k+nk]))
    if error: red(error)

def nlg1_shaders(d, stem, label, out):
    from romfs import mmap
    index, _ = _nlg('index1', d, label)
    path = stem + '.data'
    if index is None or not os.path.exists(path): return
    tables, chunks = index
    if not os.path.getsize(path): return _nlg_rows('rev1', b'', label, out, tables=tables, chunks=chunks)
    with open(path, 'rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
        _nlg_rows('rev1', data, label, out, tables=tables, chunks=chunks)

def nlg_hsog(data, label, out):
    _nlg_rows('hsog', data, label, out)

def zstd_frame_len(d, p):
    return _nlg('frame', d, offset=p)[0]

def nlg4_unzs(d):
    return _nlg('unpack', d)[1]

def _nlg_file(path):
    with open(path, 'rb') as f: return f.read()

def nlg4_shaders(d, stem, label, out):
    data = _nlg_file(stem + '.data')
    patch = _nlg_file(stem + '.patch') if os.path.exists(stem + '.patch') else b''
    _nlg_rows('rev4', b''.join((d, data, patch)), label, out, index=len(d), size=len(data))

def nlg_shaders(path, label, out):
    stem, d = path[:-len('.dict')], _nlg_file(path)
    if d[4:6] == b'\x01\x01': return nlg1_shaders(d, stem, label, out)
    if d[4:6] == NLG4_DICT: return nlg4_shaders(d, stem, label, out)
    comp, records, chunks, names = nlg_dict(d, label)
    files, lengths = [], []
    for name in names:
        if os.path.exists(stem + name):
            files.append(_nlg_file(stem + name))
            lengths.append(len(files[-1]))
        else: lengths.append(None)
    if os.path.exists(stem + '.patch'): files.append(_nlg_file(stem + '.patch'))
    _nlg_rows('legacy', b''.join(files), label, out, compressed=bool(comp), records=records, chunks=chunks, lengths=lengths)

"#,
    )
}
