//! Load the guest image directly into the rewriter's mutable bytearray.
//! The module is only returned after the loader verified the entire input.
use anyhow::{Context, Result, ensure};

const LOADER: &str = r#"def _feo_load_module(path):
    import hashlib, json, os
    reply = _feo_ctypes.create_string_buffer(4096)
    def failed():
        raise nso.Error(f"{path}: {reply.value.decode('utf-8', 'replace')}")
    try:
        name = os.fsencode(path)
        if b'\0' in name: raise ValueError('embedded null byte')
        handle = _feo_module.feo_module_open(name, reply, len(reply))
        if not handle: failed()
        try:
            bss, build_id, rows = json.loads(reply.value)
            segments = tuple((at, size) for at, size, _ in rows)
            image = bytearray(sum(segments[-1]))
            # Export the buffer for this call only. The rewriter grows it later.
            view = _feo_ctypes.byref(_feo_ctypes.c_char.from_buffer(image)) if image else None
            if not _feo_module.feo_module_read(handle, view, len(image), reply, len(reply)):
                failed()
            del view
        finally:
            _feo_module.feo_module_close(handle)
        for name, (at, size, external) in zip(nso.NAMES, rows, strict=True):
            if external is None: continue
            stored, digest = external
            dst = memoryview(image)[at:at + size]
            what = f'{path}: {name} segment'
            dst[:] = nso.zstd_segment(dst[:stored], size, what)
            if digest is not None and hashlib.sha256(dst).digest() != bytes(digest):
                raise nso.Error(f'{what} does not match its SHA-256 in the header: the file is damaged')
        return nso.Module(image, segments, bss, bytes(build_id))
    except (OSError, ValueError) as e:
        sys.exit(f'[RED] {e}')


def _feo_bind_module():
    import ctypes as c
    lib = c.CDLL(str(_FEO_PACK.with_name('libfeo_module.dylib')))
    lib.feo_module_open.argtypes = (c.c_char_p, c.c_void_p, c.c_size_t)
    lib.feo_module_open.restype = c.c_void_p
    lib.feo_module_read.argtypes = (c.c_void_p, c.c_void_p, c.c_size_t, c.c_void_p, c.c_size_t)
    lib.feo_module_read.restype = c.c_bool
    lib.feo_module_close.argtypes = (c.c_void_p,)
    lib.feo_module_close.restype = None
    return c, lib


_feo_ctypes, _feo_module = _feo_bind_module()
MOD = _feo_load_module(src)"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    const CALL: &str = "MOD = nso.cli_read(src)";
    ensure!(
        script.matches(CALL).count() == 1,
        "Unexpected module load entry"
    );
    let start = script
        .find("# An NSO, or an NRO (")
        .context("Missing module input boundary")?;
    let end = start + script[start..].find(CALL).context("Missing module input")? + CALL.len();
    script.replace_range(start..end, LOADER);
    Ok(())
}
