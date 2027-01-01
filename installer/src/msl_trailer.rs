//! Keep the pinned image writer and CLI. The Rust reader borrows the same
//! open file for footer/slice checks, inspection and streaming extraction.
use crate::{hash, pinned};
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const READER: &str = r#"def _feo_msl(f, label, op, **params):
    import ctypes as c
    import io
    if not isinstance(getattr(f, 'raw', f), io.FileIO):
        # A virtual RomFS stream may expose a descriptor for the entire
        # backing image. Preserve its visible range and BytesIO semantics.
        import shutil, tempfile
        with tempfile.TemporaryFile() as tmp:
            pos = f.tell()
            try:
                f.seek(0)
                shutil.copyfileobj(f, tmp)
                tmp.flush()
            finally: f.seek(pos)
            return _feo_msl(tmp, label, op, **params)
    # A seek through a writable buffered stream would flush pending bytes.
    if f.writable(): f.flush()
    fd = f.fileno()
    lib = _feo_msl_library()
    raw = lib.feo_msl_trailer(fd, json.dumps([str(label), dict(op=op, **params)]).encode())
    if not raw: raise ValueError('Invalid RomFS trailer response')
    try: ok, value = json.loads(c.string_at(raw))
    finally: lib.feo_msl_trailer_free(raw)
    if not ok: raise ValueError(value)
    return value


from functools import cache as _feo_cache


@_feo_cache
def _feo_msl_library():
    import ctypes as c
    lib = c.CDLL(str(Path(__file__).resolve().parents[1] / 'mac/libfeo_module.dylib'))
    lib.feo_msl_trailer.argtypes = c.c_int, c.c_char_p
    lib.feo_msl_trailer.restype = c.c_void_p
    lib.feo_msl_trailer_free.argtypes = (c.c_void_p,)
    lib.feo_msl_trailer_free.restype = None
    return lib


def check_bounds_and_trailer(f, file_size, ioff, isz, img):
    if any(n < 0 or n > _I64_MAX for n in (file_size, ioff, isz)):
        raise ValueError(f'incomplete or invalid RomFS image: {img}')
    result = _feo_msl(f, img, 'bounds', size=file_size, offset=ioff, length=isz)
    if result is not None: f.seek(file_size)
    return result


def _validate_and_list_slice(f, slice_offset, slice_size, label):
    if any(n < 0 or n > _I64_MAX for n in (slice_offset, slice_size)):
        raise ValueError(f'invalid RomFS slice bounds: {label}')
    rows = _feo_msl(f, label, 'slice', offset=slice_offset, length=slice_size, list=True)
    f.seek(slice_offset + slice_size)
    return {p if isinstance(p, str) else bytes(p).decode('utf-8', 'surrogateescape'): (d, off, n)
            for p, d, off, n in rows}


"#;

const EXTRACT: &str = r#"def inspect_msl(img):
    path = os.fspath(img)
    with open(path, 'rb') as f: return _feo_msl(f, path, 'inspect')


def extract_msl(img, out_dir):
    path, out = os.fspath(img), os.fspath(out_dir)
    if not out or '\0' in out: raise ValueError('invalid extraction output directory')
    with open(path, 'rb') as f:
        return _feo_msl(f, path, 'extract', out=out, absolute=os.path.abspath(out),
                        entries=MSL_EXTRACT_MAX_ENTRIES, bytes=MSL_EXTRACT_MAX_BYTES)


"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/tools/romfs_image.py");
    let mut script = pinned(
        &path,
        "b99102c01c643a26edeb04bfed0cfb62978f0755681b1df8e4457982a8ec222e",
    )?;
    for (start, end, replacement) in [
        ("def check_bounds_and_trailer(", "def identity(", READER),
        ("def inspect_msl(", "def parse_identity(", EXTRACT),
        // Appending a trailer only needs proof that the existing base index
        // is sound. Do not return every game file name across the bridge.
        (
            "        _validate_and_list_slice(f, 0, base_romfs_size, img_path)",
            "\n",
            "        _feo_msl(f, img_path, 'slice', offset=0, length=base_romfs_size, list=False)",
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected RomFS hook {start}"
        );
        let from = script.find(start).unwrap();
        let until = from
            + script[from..]
                .find(end)
                .context("Missing RomFS image boundary")?;
        script.replace_range(from..until, replacement);
    }
    // The folder packer and game defaults fingerprint this installed script.
    let revision = hash(
        concat!(
            include_str!("../../packer/src/msl_trailer.rs"),
            include_str!("../../packer/src/image_index.rs"),
            include_str!("../../native/romfs.rs"),
            include_str!("../../packer/Cargo.toml"),
            include_str!("../../Cargo.lock"),
        )
        .as_bytes(),
    );
    script.push_str(&format!("\n# feo shader trailer {revision}\n"));
    Ok(fs::write(path, script)?)
}
