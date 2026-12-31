//! Identify unaligned immediate stack frames that can safely be widened.
//! The image remains immutable during the search, even across overlapping
//! code ranges. Only complete, matched frames produce replacement words.
use std::{
    ffi::{CStr, c_char},
    mem::{MaybeUninit, offset_of},
    panic::catch_unwind,
    slice,
};

const SUB_SP: u32 = 0xd100_03ff;
const ADD_SP: u32 = 0x9100_03ff;
const WINDOW: usize = 64;

// A 12-bit immediate optionally shifted left by 12. In particular, rounding
// 0xff1..=0xfff up to 0x1000 must encode a shifted *one*.
fn adjust(op: u32, size: u32) -> Option<u32> {
    match size {
        0..=0xfff => Some(op | size << 10),
        0x1000..=0xfff000 if size.is_multiple_of(4096) => Some(op | 1 << 22 | (size >> 12) << 10),
        _ => None,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn feo_sp_adjust(op: u32, size: u32) -> i64 {
    adjust(op, size).map_or(-1, i64::from)
}

// Each match carries its original (sub, add, size) and both new words.
// Count beyond the caller's capacity so a small initial buffer suffices
// for ordinary modules, which have few if any misaligned frames.
type Frame = [u32; 5];
fn scan(
    image: &[u8],
    ranges: &[[u32; 2]],
    out: &mut [Frame],
    mut inside: impl FnMut(usize, &[u8; 4], u32) -> Result<bool, ()>,
) -> Result<usize, ()> {
    let mut found = 0usize;
    for &[lo, hi] in ranges {
        let start = lo as usize;
        let end = hi as usize;
        let code = image.get(start..end).ok_or(())?;
        let skip = start.next_multiple_of(4) - start;
        let Some(aligned) = code.get(skip..) else {
            continue;
        };
        for (i, word) in aligned.as_chunks::<4>().0.iter().enumerate() {
            let w = u32::from_le_bytes(*word);
            if w & 0xffc0_03ff != SUB_SP || w & (15 << 10) == 0 {
                continue;
            }
            let size = (w >> 10) & 0xfff;
            let close = ADD_SP | size << 10;
            let sub = start + skip + i * 4;
            let limit = end.min(sub + 4 + WINDOW * 4);
            for at in (sub + 4..limit).step_by(4) {
                let bytes = image.get(at..at + 4).ok_or(())?.first_chunk().ok_or(())?;
                if u32::from_le_bytes(*bytes) == close {
                    if let Some(row) = out.get_mut(found) {
                        let rounded = size.next_multiple_of(16);
                        *row = [
                            sub as u32,
                            at as u32,
                            size,
                            adjust(SUB_SP, rounded).ok_or(())?,
                            adjust(ADD_SP, rounded).ok_or(())?,
                        ];
                    }
                    found = found.checked_add(1).ok_or(())?;
                    break;
                }
                if !inside(at, bytes, size)? {
                    break;
                }
            }
        }
    }
    Ok(found)
}

fn access_width(mnemonic: &[u8], first_register: u8) -> Option<u32> {
    Some(match mnemonic {
        b"ldrb" | b"strb" | b"ldrsb" | b"ldurb" | b"sturb" | b"ldursb" => 1,
        b"ldrh" | b"strh" | b"ldrsh" | b"ldurh" | b"sturh" | b"ldursh" => 2,
        b"ldrsw" | b"ldursw" => 4,
        _ => match first_register {
            b'x' | b'd' => 8,
            b'w' | b's' => 4,
            b'q' => 16,
            b'h' => 2,
            b'b' => 1,
            _ => return None,
        },
    })
}

// Capstone 5.0 ABI from the pinned installation. Borrow the same detailed
// ARM64 decoder used by the surrounding passes. No Python calls per word.
#[repr(C)]
struct Insn {
    _id: u32,
    _address: u64,
    _size: u16,
    _bytes: [u8; 24],
    mnemonic: [c_char; 32],
    _operands: [c_char; 160],
    detail: *const Detail,
}

#[repr(C)]
struct Detail {
    _read: [u16; 20],
    _nr: u8,
    _written: [u16; 20],
    _nw: u8,
    groups: [u8; 8],
    group_count: u8,
    _writeback: u8,
    arm64: Arm64,
}

#[repr(C)]
struct Arm64 {
    _cc: u32,
    _flags: u8,
    writeback: u8,
    _post_index: u8,
    count: u8,
    operands: [MaybeUninit<Operand>; 8],
}

#[repr(C)]
struct Operand {
    _vector: [u32; 5],
    kind: u32,
    _svcr: u32,
    value: Value,
    _access: u8,
}

#[repr(C)]
union Value {
    reg: u32,
    memory: [u32; 3], // base, index, signed displacement
    _imm: i64,
}
const _: () = {
    assert!(offset_of!(Insn, detail) == 240 && size_of::<Insn>() == 248);
    assert!(offset_of!(Detail, arm64) == 96 && offset_of!(Arm64, operands) == 8);
    assert!(offset_of!(Operand, value) == 32 && size_of::<Operand>() == 56);
};

#[repr(C)]
pub(crate) struct Api {
    handle: usize,
    alloc: unsafe extern "C" fn(usize) -> *mut Insn,
    free: unsafe extern "C" fn(*mut Insn, usize),
    decode: unsafe extern "C" fn(usize, *mut *const u8, *mut usize, *mut u64, *mut Insn) -> bool,
    errno: unsafe extern "C" fn(usize) -> i32,
    regs: unsafe extern "C" fn(usize, *const Insn, *mut u16, *mut u8, *mut u16, *mut u8) -> i32,
    name: unsafe extern "C" fn(usize, u32) -> *const c_char,
}

struct Decoder<'a> {
    api: &'a Api,
    insn: *mut Insn,
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // SAFETY: the cache was allocated once by this API. Python owns
        // the handle and keeps the library loaded until after we return.
        unsafe { (self.api.free)(self.insn, 1) }
    }
}

impl Decoder<'_> {
    fn inside(&mut self, at: usize, bytes: &[u8; 4], size: u32) -> Result<bool, ()> {
        const SP: u16 = 5;
        const JUMP: u8 = 1;
        const CALL: u8 = 2;
        const RET: u8 = 3;
        const INT: u8 = 4;
        let h = self.api.handle;
        let (mut src, mut len, mut pc) = (bytes.as_ptr(), bytes.len(), at as u64);
        // SAFETY: the cache belongs exclusively to this decoder. Capstone
        // initializes a detailed instruction on success, valid until the
        // next decode. Only read the active operands and union members.
        unsafe {
            if !(self.api.decode)(h, &mut src, &mut len, &mut pc, self.insn) {
                return if (self.api.errno)(h) == 0 {
                    Ok(false)
                } else {
                    Err(())
                };
            }
            let detail = (*self.insn).detail.as_ref().ok_or(())?;
            let groups = detail
                .groups
                .get(..usize::from(detail.group_count))
                .ok_or(())?;
            let call = groups.contains(&CALL);
            if groups.contains(&RET) || (groups.contains(&JUMP) && !call) {
                return Ok(false);
            }
            if call || groups.contains(&INT) {
                return Ok(true);
            }

            let (mut read, mut written) = ([0u16; 64], [0u16; 64]);
            let (mut nr, mut nw) = (0, 0);
            if (self.api.regs)(
                h,
                self.insn,
                read.as_mut_ptr(),
                &mut nr,
                written.as_mut_ptr(),
                &mut nw,
            ) != 0
            {
                return Err(());
            }
            if written[..usize::from(nw)].contains(&SP) {
                return Ok(false);
            }
            if !read[..usize::from(nr)].contains(&SP) {
                return Ok(true);
            }
            let arm = &detail.arm64;
            if arm.writeback != 0 {
                return Ok(false);
            }
            let mut disp = None;
            let mut regs = 0u32;
            let mut first = 0;
            for raw in arm.operands.get(..usize::from(arm.count)).ok_or(())? {
                let op = raw.assume_init_ref();
                match op.kind {
                    1 => {
                        // ARM64_OP_REG
                        if regs == 0 {
                            first = op.value.reg;
                        }
                        regs += 1;
                    }
                    3 => {
                        // ARM64_OP_MEM
                        let [base, index, d] = op.value.memory;
                        if disp.is_some() || base != u32::from(SP) || index != 0 || d > size {
                            return Ok(false);
                        }
                        // Negative displacements also fail the unsigned bound.
                        disp = Some(d);
                    }
                    _ => {}
                }
            }
            let Some(d) = disp else { return Ok(false) };
            if !(1..=2).contains(&regs) {
                return Ok(false);
            }
            // Both names are NUL-terminated by Capstone. Keep aliases such
            // as fp/lr distinct from xN, as in the original frame checker.
            let name = (self.api.name)(h, first).as_ref().ok_or(())?;
            let mnemonic = CStr::from_ptr((&raw const (*self.insn).mnemonic).cast());
            Ok(access_width(mnemonic.to_bytes(), *name as u8)
                .is_some_and(|width| width * regs <= size - d))
        }
    }
}

/// Return the number of frames, or -1 on invalid input or decoder failure.
/// The caller retries with that capacity when the result exceeds its buffer.
///
/// # Safety
/// Supply a live, exclusive Capstone 5.0 ARM64 detail handle and its C API.
/// The image, range pairs and writable rows must denote separate, aligned
/// buffers of the stated lengths for the duration of this synchronous call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_frame_plan(
    api: *const Api,
    image: *const u8,
    len: usize,
    ranges: *const [u32; 2],
    count: usize,
    rows: *mut Frame,
    capacity: usize,
) -> isize {
    catch_unwind(|| -> Result<isize, ()> {
        if api.is_null()
            || image.is_null()
            || ranges.is_null()
            || rows.is_null()
            || len > isize::MAX as usize
            || count > isize::MAX as usize / size_of::<[u32; 2]>()
            || capacity > isize::MAX as usize / size_of::<Frame>()
        {
            return Err(());
        }
        // SAFETY: the adapter keeps its input, output and decoder alive and
        // disjoint until return. No slices or library pointers escape.
        let (api, image, ranges, out) = unsafe {
            (
                &*api,
                slice::from_raw_parts(image, len),
                slice::from_raw_parts(ranges, count),
                slice::from_raw_parts_mut(rows, capacity),
            )
        };
        // SAFETY: the handle is borrowed from the active decoder.
        let insn = unsafe { (api.alloc)(api.handle) };
        if insn.is_null() {
            return Err(());
        }
        let mut decoder = Decoder { api, insn };
        let n = scan(image, ranges, out, |pc, word, size| {
            decoder.inside(pc, word, size)
        })?;
        isize::try_from(n).map_err(|_| ())
    })
    .ok()
    .and_then(Result::ok)
    .unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().copied().flat_map(u32::to_le_bytes).collect()
    }

    #[test]
    fn all_immediates_and_shift_boundary() {
        for op in [SUB_SP, ADD_SP] {
            for size in 0..=4095 {
                assert_eq!(adjust(op, size), Some(op | size << 10));
                let scaled = size << 12;
                if size > 0 {
                    assert_eq!(adjust(op, scaled), Some(op | 1 << 22 | size << 10));
                    assert_eq!(feo_sp_adjust(op, scaled + 1), -1);
                }
            }
            assert_eq!(feo_sp_adjust(op, 1 << 24), -1);
        }
        let image = words(&[SUB_SP | 0xfff << 10, ADD_SP | 0xfff << 10]);
        let mut result = [[0; 5]];
        let n = scan(&image, &[[0, 8]], &mut result, |_, _, _| unreachable!());
        assert_eq!(n, Ok(1));
        assert_eq!(result[0], [0, 4, 4095, 0xd140_07ff, 0x9140_07ff]);
    }

    #[test]
    fn window_includes_closing_add_but_never_crosses_a_range() {
        let size = 23;
        for body in [0, 1, 62, 63, 64, 65] {
            let mut code = vec![0, SUB_SP | size << 10];
            code.extend(std::iter::repeat_n(0xd503_201f, body));
            code.push(ADD_SP | size << 10);
            let image = words(&code);
            let end = image.len() as u32;
            let valid = usize::from(body < WINDOW);
            let mut result = [[0; 5]];
            let n = scan(&image, &[[1, end], [4, end]], &mut result, |_, _, n| {
                Ok(n == size)
            });
            assert_eq!(n, Ok(valid * 2));
            if valid != 0 {
                assert_eq!(result[0], [4, end - 4, size, 0xd100_83ff, 0x9100_83ff]);
            }
            let split = [[0, end - 4], [end - 4, end]];
            assert_eq!(scan(&image, &split, &mut [], |_, _, _| Ok(true)), Ok(0));
            assert_eq!(
                scan(&image, &[[4, end]], &mut [], |_, _, _| Ok(false)),
                Ok(usize::from(body == 0))
            );
        }
    }

    #[test]
    fn malformed_ranges_or_decoder_failure_abort_planning() {
        let image = words(&[SUB_SP | 8 << 10, 0, ADD_SP | 8 << 10]);
        for pair in [[0, 13], [10, 9], [u32::MAX, u32::MAX]] {
            assert_eq!(scan(&image, &[pair], &mut [], |_, _, _| Ok(true)), Err(()));
        }
        assert_eq!(
            scan(&image[..7], &[[0, 7]], &mut [], |_, _, _| Ok(true)),
            Err(())
        );
        assert_eq!(
            scan(&image, &[[0, 12]], &mut [], |_, _, _| Err(())),
            Err(())
        );
    }
}
