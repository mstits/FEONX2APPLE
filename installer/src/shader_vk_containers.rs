//! Let Rust validate container records in place. Python still owns the source
//! buffer and returns the public generators' original slice types.
use anyhow::{Context, Result, ensure};

const ABI: &str = r#"
    ranges = ctypes.POINTER(ctypes.c_size_t * 2)
    scan_modules = lib.feo_vk_modules
    scan_modules.argtypes = (ctypes.c_char_p, ctypes.c_size_t, ctypes.c_ubyte, ctypes.POINTER(ranges))
    scan_modules.restype = ctypes.c_size_t
    free_modules = lib.feo_vk_modules_free
    free_modules.argtypes = (ranges, ctypes.c_size_t)
    free_modules.restype = None

    def vk_modules(data, kind):
        # ctypes releases the GIL. Snapshot mutable buffers before borrowing.
        if not isinstance(data, bytes): data = bytes(data)
        pairs = ranges()
        count = scan_modules(data, len(data), kind, ctypes.byref(pairs))
        try:
            for i in range(count):
                start, size = pairs[i]
                yield start, start + size
        finally:
            free_modules(pairs, count)

    transform.vk_modules = vk_modules
"#;

const BGFX: &str = r#"def bgfx_modules(data):
    for start, end in _feo_shader.vk_modules(data, 0):
        yield start, bytes(data[start:end])


"#;
const FSL: &str = r#"def fsl_modules(data):
    yield from [(start, data[start:end]) for start, end in _feo_shader.vk_modules(data, 1)]


"#;

pub(crate) fn adapt(script: &mut String, abi: &mut String) -> Result<()> {
    let marker = "    return transform\n";
    ensure!(abi.matches(marker).count() == 1, "Unexpected shader bridge");
    for (begin, end, replacement) in [
        ("def bgfx_modules(", "def ucfb_chunks(", BGFX),
        ("def fsl_modules(", "def crab_modules(", FSL),
    ] {
        ensure!(
            script.matches(begin).count() == 1 && script.matches(end).count() == 1,
            "Unexpected Vulkan container boundary {begin}"
        );
        let lo = script.find(begin).context("Vulkan container start")?;
        let hi = script[lo..].find(end).context("Vulkan container end")?;
        script.replace_range(lo..lo + hi, replacement);
    }
    abi.insert_str(abi.find(marker).context("Vulkan container bridge")?, ABI);
    Ok(())
}
