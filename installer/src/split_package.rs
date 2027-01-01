//! Hand the writer borrowed resident buffers and references to worker spool
//! files. The splitter never joins resident programs into a second large blob.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def write_packages(pkg, keys):",
        "def source_files(",
        r#"def write_packages(pkg, keys):
    import ctypes as c
    from pathlib import Path
    class Input(c.Structure):
        _fields_ = [('data', c.c_char_p), ('size', c.c_size_t)]
    lib = c.CDLL(str(Path(__file__).resolve().parents[2] / 'mac/libfeo_shader.dylib'))
    lib.feo_split_write.argtypes = (c.c_char_p, c.c_size_t, c.POINTER(Input), c.c_size_t)
    lib.feo_split_write.restype = c.c_void_p
    lib.feo_shader_free.argtypes, lib.feo_shader_free.restype = (c.c_void_p,), None
    if _SPOOL_FH is not None: _SPOOL_FH.flush()
    descriptors, buffers = [], []
    for key, (where, stage, ctl, code) in keys.items():
        spool = None
        if isinstance(ctl, SpoolRef): spool = (str(ctl.path), ctl.off, ctl.nctl, ctl.ncode)
        else: buffers.extend((bytes(ctl), bytes(code)))
        descriptors.append((key, where, stage, spool))
    request = json.dumps([str(pkg), GROUPS, STAGE_NAME, descriptors], ensure_ascii=False, separators=(',',':')).encode()
    views = (Input * len(buffers))(*(Input(b, len(b)) for b in buffers))
    raw = lib.feo_split_write(request, len(request), views, len(views))
    if not raw: raise RuntimeError('Rust shader package writer failed')
    try: status, result = json.loads(c.string_at(raw))
    finally: lib.feo_shader_free(raw)
    if status > 0: raise OSError(status, result)
    if status:
        if result.startswith('struct.error: '): raise struct.error(result[14:])
        red(result)
    rows, facts, stat = result
    return list(map(tuple, rows)), facts, collections.Counter(stat)


"#,
    )
}
