//! Maxwell control flow used by the shader splitter and VertexA/VertexB linker.
//! Opcode prefixes and operand positions follow Ryujinx.Graphics.Shader's
//! InstTable, InstExit and InstBra. Every fourth word schedules the next three.
use std::{panic::catch_unwind, slice};

const SPH: usize = 0x50;
const A_HEADER: usize = 0x30;
const FETCH: usize = 32;
const EXIT: u64 = 0xe30;
const BRA: u64 = 0xe24;
const TRUE: u64 = 15;

fn has_exit(code: &[u8], c1: usize) -> bool {
    let start = if code.starts_with(&0x12345679u32.to_le_bytes()) {
        0x100
    } else {
        0
    };
    let end = if (start + 1..=code.len()).contains(&c1) {
        c1
    } else {
        code.len()
    };
    let Some(body) = code.get(start..end) else {
        return false;
    };
    let mut found = false;
    for group in body.chunks(FETCH) {
        let Some((control, instructions)) = group.as_chunks::<8>().0.split_first() else {
            break;
        };
        // This bit cannot be set in a group of three 21-bit schedules.
        // Check every group even after finding an early exit.
        if control[7] & 0x80 != 0 {
            return false;
        }
        found |= instructions
            .iter()
            .any(|word| u64::from_le_bytes(*word) >> 52 == EXIT);
    }
    found
}

#[repr(i32)]
pub(crate) enum Failure {
    Layout = -1,
    Constants = -2,
    Internal = -3,
    Distance = -4,
}

// InstOp.GetAbsoluteAddress sign-extends BRA's 24-bit displacement,
// relative to the next word. Preserve predicate, inversion and CC bits.
fn branch_to_b(inst: u64, distance: usize) -> Result<u64, Failure> {
    if distance > 0x7fffff {
        return Err(Failure::Distance);
    }
    Ok((BRA << 52) | ((distance as u64) << 20) | (inst & 0xfffff))
}

fn word(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

fn vertex_part(flags: u32, stage: u32) -> bool {
    flags & 0x1f == 1 && (flags >> 10) & 0xf == stage
}

// Return [merged length, constant start, constant end] in the original
// address space. The caller reads constants from its original input, which
// is distinct from the scratch buffer compacted here.
pub(crate) fn merge(code: &mut [u8], ctl: &[u8]) -> Result<Option<[usize; 3]>, Failure> {
    if code.len() < A_HEADER + SPH
        || ctl.len() < 0x760
        || word(code, 0) != 0x12345678
        || !vertex_part(word(code, A_HEADER), 0)
    {
        return Ok(None);
    }
    let a = word(ctl, 0x748) as usize;
    let a_len = word(ctl, 0x74c) as usize;
    let b = word(ctl, 0x754) as usize;
    let b_len = word(ctl, 0x758) as usize;
    if a | a_len | b | b_len == 0 {
        return Ok(None);
    }
    let constant = word(ctl, 0x700) as usize;
    let a_end = a.checked_add(a_len).ok_or(Failure::Layout)?;
    let b_end = b.checked_add(b_len).ok_or(Failure::Layout)?;
    if a != A_HEADER
        || a_len < SPH
        || b_len < SPH
        || a_end > constant
        || constant > b
        || b_end > code.len()
        || !(a_len - SPH).is_multiple_of(FETCH)
        || !(b_len - SPH).is_multiple_of(FETCH)
        || !vertex_part(word(code, b), 1)
    {
        return Err(Failure::Layout);
    }
    // Some writers put constants after B with a 0x30-byte header before B.
    // Otherwise constants precede B and its trailing padding must be zero.
    let (begin, end) = if b - constant == A_HEADER {
        (b_end, code.len())
    } else {
        if code[b_end..].iter().any(|&v| v != 0) {
            return Err(Failure::Constants);
        }
        (constant, b)
    };
    for i in 0..20 {
        let at = a + 4 * i;
        let lhs = word(code, at);
        let rhs = word(code, b + 4 * i);
        let value = match i {
            0 => rhs | (lhs & !(0xf << 10)),
            1..=3 => (rhs & 0xff000000) | (lhs & 0xffffff).max(rhs & 0xffffff),
            4 => rhs,
            _ => lhs | rhs,
        };
        code[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut distance = a_len - SPH;
    for group in code[a + SPH..a_end].as_chunks_mut::<FETCH>().0 {
        distance -= 8; // control word
        for slot in group[8..].as_chunks_mut::<8>().0 {
            distance -= 8;
            let inst = u64::from_le_bytes(*slot);
            if inst >> 52 == EXIT && inst & 0x1f == TRUE {
                *slot = branch_to_b(inst, distance)?.to_le_bytes();
            }
        }
    }
    code.copy_within(b + SPH..b_end, a_end);
    Ok(Some([a_end + (b_len - SPH), begin, end]))
}

/// # Safety
/// `data` must be readable for `len` bytes and live throughout the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_compute_exit(data: *const u8, len: usize, c1: usize) -> bool {
    if data.is_null() || len > isize::MAX as usize {
        return false;
    }
    // SAFETY: ctypes retains the immutable input throughout the call.
    let bytes = unsafe { slice::from_raw_parts(data, len) };
    catch_unwind(|| has_exit(bytes, c1)).unwrap_or(false)
}

/// Return 0 for one part, 1 for a linked program or a negative diagnostic.
/// Discard the scratch buffer unless the return value is 1.
///
/// # Safety
/// Inputs are disjoint. `data` is writable for `len` bytes, `ctl` readable
/// for `size` bytes and `layout` writable and aligned for three size_t values.
/// The caller holds all buffers live and exclusive for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_vertex_ab(
    data: *mut u8,
    len: usize,
    ctl: *const u8,
    size: usize,
    layout: *mut [usize; 3],
) -> i32 {
    if data.is_null() || ctl.is_null() || layout.is_null() || len.max(size) > isize::MAX as usize {
        return Failure::Internal as i32;
    }
    let result = catch_unwind(|| {
        // SAFETY: ctypes holds the scratch bytearray and distinct constant
        // control section live for this call.
        unsafe {
            merge(
                slice::from_raw_parts_mut(data, len),
                slice::from_raw_parts(ctl, size),
            )
        }
    });
    match result {
        Ok(Ok(None)) => 0,
        Ok(Ok(Some(info))) => {
            // SAFETY: caller supplies an aligned three-element output array.
            unsafe {
                layout.write(info);
            }
            1
        }
        Ok(Err(why)) => why as i32,
        Err(_) => Failure::Internal as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exit_requires_a_real_instruction_slot_and_complete_word() {
        let mut buf = [0u8; 64];
        buf[8..16].copy_from_slice(&(EXIT << 52).to_le_bytes());
        assert!(has_exit(&buf, 16));
        assert!(!has_exit(&buf, 15));
        buf[39] = 0x80;
        assert!(!has_exit(&buf, 0));
        assert!(has_exit(&buf, 39));
        assert!(!has_exit(&buf[8..], 0));
    }
    #[test]
    fn link_preserves_predicate_and_refuses_wrapping_branches() {
        for p in 0..16 {
            let exit = (EXIT << 52) | (p << 16) | TRUE;
            for distance in [0, 8, 0x7ffff8] {
                let Ok(branch) = branch_to_b(exit, distance) else {
                    panic!("branch in range")
                };
                assert_eq!(branch >> 52, BRA);
                assert_eq!(branch & 0xfffff, exit & 0xfffff);
                assert_eq!(((branch >> 20) as i32) << 8 >> 8, distance as i32);
            }
            assert!(matches!(
                branch_to_b(exit, 0x800000),
                Err(Failure::Distance)
            ));
        }
    }

    #[test]
    fn no_output_on_invalid_pointers() {
        // SAFETY: null pointers are rejected before a buffer access.
        unsafe {
            assert_eq!(
                feo_shader_vertex_ab(
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut()
                ),
                -3
            );
            assert!(!feo_shader_compute_exit(std::ptr::null(), 0, 0));
        }
    }
}
