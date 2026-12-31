//! The offline Mac build reads the same SPH fields as the Ryujinx
//! translator. Pass only fixed-size prefixes across the Python boundary.
#[path = "../../translator/src/header.rs"]
mod header;
use header::{SIZE, ShaderHeader};

const EARLY: u64 = 1;
const EARLY_READ_ONLY: u64 = 2;
const DISCARD: u64 = 4;
const HAS_OMAP: u64 = 8;

// Callers of the metadata-only helpers can supply incomplete headers.
// Their original minimum sizes differ. Zero-fill fields beyond the range,
// but only expose fields present in full in the original buffer.
unsafe fn prefix<const N: usize>(data: *const u8, len: usize) -> [u8; N] {
    let mut bytes = [0; N];
    if !data.is_null() {
        // SAFETY: the input is readable for len bytes and bytes is local.
        unsafe { data.copy_to_nonoverlapping(bytes.as_mut_ptr(), len.min(N)) };
    }
    bytes
}

/// Return the output map in bits 32..63 and the shader flags in bits 0..3.
/// If the shader writes depth, forced early tests would use the wrong value.
/// A shader writing colour and capable of discard can only use the early
/// variant for draws with read-only depth.
///
/// # Safety
/// The caller keeps both byte ranges readable during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_pixel(
    code: *const u8,
    len: usize,
    ctl: *const u8,
    ctl_len: usize,
) -> u64 {
    if len < 4 || code.is_null() {
        return 0;
    }
    // SAFETY: the input is shared, valid and pinned for the call.
    let bytes = unsafe { prefix::<SIZE>(code, len) };
    let header = ShaderHeader(&bytes);
    let mut flags = if header.kills_pixels() { DISCARD } else { 0 };
    if len < SIZE {
        return flags;
    }
    let targets = header.omap_targets();
    flags |= HAS_OMAP | (u64::from(targets) << 32);
    if header.omap_depth() || ctl.is_null() || ctl_len < 0x48 {
        return flags;
    }
    // SAFETY: no access extends past either the supplied control length
    // or the last byte of interest, the Maxwell EarlyZForce flag.
    let ctl = unsafe { std::slice::from_raw_parts(ctl, ctl_len.min(0x719)) };
    let ampere = ctl.starts_with(&[0x34, 0x12, 0x76, 0x98, 0xc9, 0, 0, 0]);
    let offset = if ampere { 0x5b } else { 0x718 };
    if ctl.get(offset).is_some_and(|&byte| byte != 0) {
        flags |= if targets != 0 && header.kills_pixels() {
            EARLY_READ_ONLY
        } else {
            EARLY
        };
    }
    flags
}

/// Return one component mask per generic fragment attribute.
///
/// # Safety
/// The code buffer must be readable for len bytes. The separate output
/// buffer has at least 32 writable bytes. Neither pointer is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_reads(code: *const u8, len: usize, masks: *mut u8) -> bool {
    if len < 0x38 || code.is_null() || masks.is_null() {
        return false;
    }
    // SAFETY: input and output are live, separate caller-owned allocations.
    let bytes = unsafe { prefix::<SIZE>(code, len) };
    let mut rows = [0; 32];
    for (out, components) in rows.iter_mut().zip(ShaderHeader(&bytes).interpolation()) {
        *out = components[0]
            .to_le_bytes()
            .into_iter()
            .enumerate()
            .fold(0, |mask, (lane, mode)| mask | (u8::from(mode != 0) << lane));
    }
    // SAFETY: masks has room for all 32 component masks.
    unsafe { masks.cast::<[u8; 32]>().write(rows) };
    true
}

/// Sum the thread-local memory of a task or mesh shader.
///
/// # Safety
/// The provided code range must remain readable until this call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_local(code: *const u8, len: usize) -> u32 {
    if len < 16 {
        return 0;
    }
    // SAFETY: the input range stays live for this call.
    let bytes = unsafe { prefix::<SIZE>(code, len) };
    let [low, high, crs] = ShaderHeader(&bytes).local_sizes();
    low + high + crs / 32
}
