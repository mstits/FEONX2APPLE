//! The splitter accepts bytes and read-only mappings. Use CPython's buffer
//! protocol for mapped archives, without materializing an archive-sized copy.
use anyhow::Result;

pub(crate) const BRIDGE: &str = r#"
def _scan_data(kind, data, **fields):
    import ctypes as c, json
    if not hasattr(_scan_data, 'ffi'):
        from pathlib import Path
        lib = c.CDLL(str(Path(__file__).resolve().parents[1] / 'mac/libfeo_shader.dylib'))
        size, ptr = c.c_size_t, c.c_void_p
        class Buffers(c.Structure):
            _fields_ = [('json',ptr),('length',size),('data',ptr),('size',size)]
        class View(c.Structure):   # Py_buffer (CPython stable ABI, 3.11+)
            _fields_ = [('buf',ptr),('obj',ptr),('len',c.c_ssize_t),('itemsize',c.c_ssize_t),
                        ('readonly',c.c_int),('ndim',c.c_int),('format',ptr),('shape',ptr),
                        ('strides',ptr),('suboffsets',ptr),('internal',ptr)]
        get = c.pythonapi['PyObject_GetBuffer']
        get.argtypes, get.restype = (c.py_object,c.POINTER(View),c.c_int), c.c_int
        release = c.pythonapi['PyBuffer_Release']
        release.argtypes, release.restype = (c.POINTER(View),), None
        lib.feo_split_scan.argtypes = (ptr,size,c.c_char_p,size)
        lib.feo_split_scan.restype = c.POINTER(Buffers)
        lib.feo_split_free.argtypes, lib.feo_split_free.restype = (ptr,), None
        _scan_data.ffi = lib, View, get, release
    lib, View, get, release = _scan_data.ffi
    request = json.dumps([kind,fields],ensure_ascii=False,allow_nan=False,separators=(',',':')).encode()
    if isinstance(data, bytes):
        raw = lib.feo_split_scan(data, len(data), request, len(request))
    else:
        with memoryview(data) as buf:
            if not buf.readonly or not buf.c_contiguous: data = bytes(buf)
            view = View()
            get(data, view, 0)
            try: raw = lib.feo_split_scan(view.buf, view.len, request, len(request))
            finally: release(view)
    if not raw: raise RuntimeError('Rust shader reader failed')
    try:
        result = raw.contents
        ok, value = json.loads(c.string_at(result.json, result.length))
        if not ok: raise ValueError(value)
        return value, c.string_at(result.data, result.size)
    finally: lib.feo_split_free(raw)

"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    crate::shader_split::section(
        script,
        "\nSTAGES = ",
        "STAGES = ",
        r#"
def _scan_data(kind, data, **fields):
    from decomp import _scan_data as scan
    return scan(kind, data, **fields)

"#,
    )
}
