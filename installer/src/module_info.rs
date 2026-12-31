//! Bind the guest layout planner in the loaded module library. Keep profile
//! decisions and the one-shot rewriter retry in the Python driver.
use anyhow::{Context, Result, ensure};

const PLAN: &str = r#"class _FeoModuleInfo(_feo_ctypes.Structure):
    _fields_ = ([(k, _feo_ctypes.c_int64) for k in (
        'key_page', 'timing_page', 'patch_off', 'image_size', 'file_image_len',
        'front', 'back_off', 'back_min', 'split', 'append', 'state_off')] +
        [(k, _feo_ctypes.c_bool) for k in ('far', 'big', 'two', 'gap')])


class _FeoModuleOutput(_feo_ctypes.Structure):
    _fields_ = [(k, _feo_ctypes.c_int64) for k in (
        'required_front', 'front_pad', 'back_len', 'back_pad')]


def _feo_layout(mod, state):
    c, lib = _feo_ctypes, _feo_module
    lib.feo_module_info.argtypes = (c.c_int64, c.c_uint32, c.c_uint32, c.c_bool, c.c_int64)
    lib.feo_module_info.restype = _FeoModuleInfo
    lib.feo_module_pages.argtypes = (_FeoModuleInfo, c.c_bool, c.c_bool, c.c_bool)
    lib.feo_module_pages.restype = _FeoModuleInfo
    lib.feo_module_output.argtypes = (c.c_int64, c.c_int64)
    lib.feo_module_output.restype = _FeoModuleOutput
    args = len(mod.image), mod.bss, mod.text_end, state
    info = lib.feo_module_info(*args, 0)
    if info.big and 'DM_PATCH_FRONT' in os.environ:
        retry = int(os.environ['DM_PATCH_FRONT'], 0)
        if not 0 <= retry < 1 << 63: raise ValueError('Invalid DM_PATCH_FRONT')
        info = lib.feo_module_info(*args, retry)
    if not info.timing_page: raise ValueError('Invalid guest module layout')
    return info


_feo_info = _feo_layout(MOD, HAS_CHEAT_BAKE)
IMG, TEXT_END = MOD.image, MOD.text_end
RO_OFF, DATA_OFF = MOD.segments[1][0], MOD.segments[2][0]
if _feo_info.append: IMG.extend(bytes(_feo_info.append))
FAR, BIG_TEXT, TWO, GAP = _feo_info.far, _feo_info.big, _feo_info.two, _feo_info.gap
FRONT, BACK_OFF, BACK_MIN = _feo_info.front, _feo_info.back_off, _feo_info.back_min
SPLIT = _feo_info.split if TWO else None
KEY_PAGE_OFF, PATCH_OFF = _feo_info.key_page, _feo_info.patch_off
FILE_IMAGE_LEN, IMAGE_SIZE = _feo_info.file_image_len, _feo_info.image_size

"#;

const PAGES: &str = r#"_feo_pages = _feo_module.feo_module_pages(
    _feo_info, bool(HAS_FRAME_STEP or LIQUID_SITES or LEVEL5_STARTUP),
    bool(FPS_CUTS or HAS_STUB_SCRATCH), HAS_CHEAT_BAKE and NAME == 'main')
if not _feo_pages.timing_page: raise ValueError('Invalid guest module page placement')
PATCH_OFF, IMAGE_SIZE, CHEAT_STATE_OFF = _feo_pages.patch_off, _feo_pages.image_size, _feo_pages.state_off
"#;

const WRITE: &str = r#"_feo_out = _feo_module.feo_module_output(len(patch_front), len(patch_back))
if not _feo_out.required_front: raise ValueError('Invalid guest module output sizes')
BACK_LEN = _feo_out.back_len
if FAR:
    if len(patch) > FRONT - 0x4000:
        if BIG_TEXT and 'DM_PATCH_FRONT' not in os.environ:
            need = _feo_out.required_front
            print(f'{NAME}: patch area of {len(patch):#x} bytes does not fit in {FRONT:#x} before the base; rewriting again with {need:#x}', flush=True)
            os.execve(sys.executable, [sys.executable] + sys.argv, dict(os.environ, DM_PATCH_FRONT=hex(need)))
        raise AssertionError(f'patch area of {len(patch):#x} bytes does not fit in the {FRONT:#x} before the base')
    if TWO:
        assert IMAGE_SIZE <= BACK_OFF, 'back patch area overlaps the key page, frame step page or cheat state page'
        IMAGE_SIZE = BACK_OFF + BACK_LEN
# Preserve the caller's buffers. Only the alignment gaps need new storage.
_feo_pad = bytes((FILE_IMAGE_LEN if FAR else PATCH_OFF) - len(IMG))
with open(P('patched.bin'), 'wb') as _feo_file:
    _feo_file.writelines((IMG, _feo_pad, patch_front))
    if TWO:
        _feo_file.writelines((bytes(_feo_out.front_pad), patch_back, bytes(_feo_out.back_pad)))
"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (first, next, replacement) in [
        (
            "# Every jump between the patch area",
            "# ---- Registered patches",
            PLAN,
        ),
        (
            "TIMING_PAGE = KEY_PAGE_OFF + 0x4000",
            "\nif LIQUID_SITES and TIMING_PAGE",
            "TIMING_PAGE = _feo_info.timing_page",
        ),
        (
            "if HAS_FRAME_STEP or LIQUID_SITES or LEVEL5_STARTUP or FPS_CUTS or HAS_STUB_SCRATCH:",
            "ALIAS_APPLIED = ",
            PAGES,
        ),
        (
            "CHEAT_STATE_OFF = 0\nif HAS_CHEAT_BAKE",
            "CHEAT_CAVE_ADDRS = set()",
            "",
        ),
        (
            "BACK_LEN = (len(patch_back)",
            "import hashlib\ndef movie_native_color_keys()",
            WRITE,
        ),
    ] {
        ensure!(
            script.matches(first).count() == 1 && script.matches(next).count() == 1,
            "Unexpected guest layout hook {first}"
        );
        let start = script.find(first).context("Missing module layout start")?;
        let stop = script.find(next).context("Missing module layout end")?;
        ensure!(start < stop, "Unexpected module layout order");
        script.replace_range(start..stop, replacement);
    }
    Ok(())
}
