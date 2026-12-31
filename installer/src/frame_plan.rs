//! Use the rewriter's existing ARM64 decoder and mutable image in process.
//! Keep the public frame-search and immediate helpers for standalone probes.
use anyhow::{Context, Result, ensure};

const FRAMES: &str = r#"def odd_sp_frames(img, ranges, md):
    return [(s, a, size) for s, a, size, _, _ in _feo_frame_plan(img, ranges, md)]


def sp_adjust(op, n):
    c, adjust = _feo_ctypes, _feo_module.feo_sp_adjust
    adjust.argtypes, adjust.restype = (c.c_uint32, c.c_uint32), c.c_int64
    word = adjust(op, n) if 0 <= n <= 0xffffffff else -1
    if word < 0: raise AssertionError(hex(n))
    return word


def _feo_frame_plan(img, ranges, md):
    from array import array
    c, plan = _feo_ctypes, _feo_module.feo_frame_plan
    if capstone.cs_version()[:2] != (5, 0) or md.arch != capstone.CS_ARCH_ARM64 or not md.detail or md.skipdata:
        raise ValueError('Stack frame planning requires Capstone 5.0 ARM64 detail')
    if not img: return []
    funcs = ('cs_malloc', 'cs_free', 'cs_disasm_iter', 'cs_errno', 'cs_regs_access', 'cs_reg_name')
    api = (c.c_void_p * 7)(md.csh.value, *(c.cast(getattr(capstone._cs, f), c.c_void_p) for f in funcs))
    bounds = array('I', (n for lo, hi in ranges for n in (lo, hi)))
    if not bounds: return []
    pairs = (c.c_uint32 * len(bounds)).from_buffer(bounds)
    view = c.c_char_p(img) if isinstance(img, bytes) else c.byref(c.c_char.from_buffer(img))
    plan.argtypes = (c.c_void_p, c.c_void_p, c.c_size_t, c.c_void_p, c.c_size_t, c.c_void_p, c.c_size_t)
    plan.restype = c.c_ssize_t
    capacity = 32
    while True:
        rows = (c.c_uint32 * 5 * capacity)()
        count = plan(api, view, len(img), pairs, len(bounds) // 2, rows, capacity)
        if count < 0: raise ValueError('Invalid ARM64 frame scan')
        if count <= capacity: return rows[:count]
        capacity = count


for s, a, size, _feo_sub, _feo_add in _feo_frame_plan(IMG, CODE_RANGES, md):
    struct.pack_into('<I', IMG, s, _feo_sub)
    struct.pack_into('<I', IMG, a, _feo_add)
    stat('sp_frame')
"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    const START: &str = "def odd_sp_frames(img, ranges, md):";
    const END: &str = "def trinity_completer_sites(img, ranges):";
    ensure!(
        script.matches(START).count() == 1 && script.matches(END).count() == 1,
        "Unexpected ARM64 frame pass boundaries"
    );
    let start = script.find(START).context("Missing ARM64 frame search")?;
    let end = script
        .find(END)
        .context("Missing end of ARM64 frame pass")?;
    ensure!(start < end, "Invalid ARM64 frame pass order");
    script.replace_range(start..end, FRAMES);
    Ok(())
}
