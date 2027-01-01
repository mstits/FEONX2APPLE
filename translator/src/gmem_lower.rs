// SPDX-License-Identifier: MIT
//! Global memory access sites lowered to the pinned Ryujinx IR.
//! Adapted from nxnative's GlobalToStorage.cs and GlobalToStorage.UnifiedGmem.cs
//! (Ryujinx Team and Contributors). No managed object addresses cross the ABI.

const ADD: i32 = 2;
const CAS: i32 = 5;
const BARRIER: i32 = 14;
const AND: i32 = 20;
const OR: i32 = 23;
const CALL: i32 = 27;
const LE: i32 = 39;
const LT: i32 = 40;
const SELECT: i32 = 42;
const LOAD: i32 = 79;
const MEMORY_BARRIER: i32 = 91;
const MUL: i32 = 95;
const SHL: i32 = 104;
const SHR: i32 = 106;
const STORE: i32 = 113;
const SUB: i32 = 114;
const BUFFER: i32 = 6;
const LOCAL: i32 = 7;
const GLOBAL: i32 = 11;
const HEADER_START: i32 = (1 << 14) * 8;

pub(crate) const HEADER: i32 = 0;
pub(crate) const INVARIANT: i32 = 1;
pub(crate) const ADDRESS: i32 = 2;
pub(crate) const WINDOW: i32 = 3;
pub(crate) const MEMBER: i32 = 4;
pub(crate) const INLINE: i32 = 5;
pub(crate) const HELPER: i32 = 6;
pub(crate) const OFFSET: i32 = 7;

pub(crate) const RECONSTRUCT: i32 = 1;
pub(crate) const ZERO_HIGH: i32 = 2;
pub(crate) const DYNAMIC: i32 = 4;
pub(crate) const HAS_HEADER: i32 = 8;
pub(crate) const HAS_INVARIANT: i32 = 16;
pub(crate) const RETURNS: i32 = 32;
pub(crate) const GUARDED: i32 = 64;
pub(crate) const HAS_OFFSET: i32 = 128;
const UNALIGNED: i32 = 256;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Request {
    pub(crate) mode: i32,
    pub(crate) op: i32,
    pub(crate) kind: i32,
    pub(crate) sources: i32,
    pub(crate) binding: i32,
    pub(crate) flags: i32,
    pub(crate) followers: i32,
    pub(crate) mask: i32,
    pub(crate) min: i32,
    pub(crate) max: i32,
    pub(crate) end: i32,
    pub(crate) align_op: i32,
    pub(crate) align_value: i32,
    pub(crate) delta: i32,
    pub(crate) memory: [i32; 6],
}

const _: () = assert!(size_of::<Request>() == 80);

impl Request {
    fn has(self, flag: i32) -> bool {
        self.flags & flag != 0
    }

    // A dynamic offset that is a multiple of the entire window cannot
    // carry into the next multiple. This also covers a mask added here.
    fn cannot_wrap(self) -> bool {
        if self.min < 0 || self.max < self.min {
            return false;
        }
        let align = if self.mask != -1 {
            low_bit(self.mask)
        } else {
            match self.align_op {
                SHL if (1..31).contains(&self.align_value) => 1u32 << self.align_value,
                AND | MUL => low_bit(self.align_value),
                _ => 0,
            }
        };
        (self.max as u32) < align
    }
}

fn low_bit(value: i32) -> u32 {
    1u32.checked_shl(value.trailing_zeros()).unwrap_or(0)
}

// Positive IDs refer to generated locals. Negative IDs refer to operands
// owned by the caller. A zero followed by a word encodes a new constant.
#[derive(Clone, Copy)]
enum Value {
    Slot(i32),
    Const(i32),
}
use Value::{Const, Slot};
const LO: Value = Slot(-1);
const HI: Value = Slot(-2);
const DYN: Value = Slot(-3);
const HDR: i32 = -4;
const INV: i32 = -14;
const BASE: i32 = -21;
const FIRST: i32 = -26;
const FOLLOWER: i32 = -29;
const SOURCE: i32 = -32;

struct Plan<'a> {
    words: &'a mut [i32],
    n: usize,
    slots: i32,
}

impl Plan<'_> {
    fn push(&mut self, v: i32) -> Option<()> {
        *self.words.get_mut(self.n)? = v;
        self.n += 1;
        Some(())
    }

    fn emit(&mut self, op: i32, kind: i32, dst: i32, args: &[Value]) -> Option<()> {
        self.push(op | (kind << 8) | ((args.len() as i32) << 16))?;
        self.push(dst)?;
        for &arg in args {
            match arg {
                Slot(id) => self.push(id)?,
                Const(literal) => {
                    self.push(0)?;
                    self.push(literal)?;
                }
            }
        }
        Some(())
    }

    fn temp(&mut self, op: i32, args: &[Value]) -> Option<Value> {
        self.slots += 1;
        self.emit(op, 0, self.slots, args)?;
        Some(Slot(self.slots))
    }

    fn reconstruct(&mut self, req: Request) -> Option<[Value; 2]> {
        if !req.has(RECONSTRUCT) {
            return Some([LO, HI]);
        }
        let lo = self.temp(SHL, &[LO, Const(4)])?;
        let mut high = self.temp(SHR, &[LO, Const(28)])?;
        if !req.has(ZERO_HIGH) {
            let upper = self.temp(SHL, &[HI, Const(4)])?;
            high = self.temp(OR, &[upper, high])?;
        }
        Some([lo, self.temp(AND, &[high, Const(0x1ffff)])?])
    }

    // Allocate slots 1..3 to the start address and effective limit. Opcode
    // zero publishes an alias without creating an extra shader instruction.
    fn address(&mut self, req: Request) -> Option<()> {
        self.slots = 3;
        let [mut lo, mut hi] = self.reconstruct(req)?;
        let dynamic = req.has(DYNAMIC);
        let displacement = if !dynamic {
            Const(req.min)
        } else {
            let d = if req.mask == -1 {
                DYN
            } else {
                self.temp(AND, &[DYN, Const(req.mask)])?
            };
            if req.min == 0 {
                d
            } else {
                self.temp(ADD, &[d, Const(req.min)])?
            }
        };
        if dynamic || req.min != 0 {
            let sum = self.temp(ADD, &[lo, displacement])?;
            let lt = self.temp(LT, &[sum, lo])?;
            let carry = self.temp(SELECT, &[lt, Const(1), Const(0)])?;
            lo = sum;
            hi = self.temp(ADD, &[hi, carry])?;
        }
        let span = req.max.wrapping_sub(req.min);
        let mut limit = Const(req.end.wrapping_sub(req.min));
        if dynamic && span != 0 && !req.cannot_wrap() {
            let valid = self.temp(LE, &[displacement, Const(!span)])?;
            limit = self.temp(SELECT, &[valid, limit, Const(0)])?;
        }
        for (i, v) in [lo, hi, limit].into_iter().enumerate() {
            self.emit(0, 0, i as i32 + 1, &[v])?;
        }
        Some(())
    }

    fn base(&mut self, req: Request) -> Option<()> {
        let mut args = [Const(0); 20];
        args[0] = Const(req.binding);
        let invariant = req.mode == INVARIANT;
        self.slots = if invariant { 7 } else { 6 };
        let mut n = if invariant {
            args[1..3].copy_from_slice(&self.reconstruct(req)?);
            3
        } else {
            fill(&mut args[1..4], FIRST);
            4
        };
        fill(&mut args[n..n + 10], HDR);
        n += 10;
        if !invariant && req.has(HAS_INVARIANT) {
            fill(&mut args[n..n + 6], INV);
            n += 6;
        }
        // A loop preheader retains the map index for later accesses.
        // A window keeps only the two host pointers and the split.
        let loads = if invariant { 6 } else { 5 };
        self.emit(CALL, 0, loads + 1, &args[..n])?;
        for i in 0..loads {
            self.emit(LOAD, LOCAL, i + 1, &[Const(req.memory[i as usize])])?;
        }
        Some(())
    }

    fn helper(&mut self, req: Request) -> Option<()> {
        if !(2..=8).contains(&req.sources) || !(0..=3).contains(&req.followers) {
            return None;
        }
        let mut args = [Const(0); 32];
        args[0] = Const(req.binding);
        let mut n = 1;
        if req.has(HAS_OFFSET) {
            args[n] = LO;
            n += 1;
        }
        for i in (if req.has(HAS_OFFSET) { 2 } else { 0 })..req.sources {
            args[n] = Slot(SOURCE - i);
            n += 1;
        }
        for i in 0..req.followers {
            args[n] = Slot(FOLLOWER - i);
            n += 1;
        }
        if req.has(HAS_HEADER) {
            fill(&mut args[n..n + 10], HDR);
            n += 10;
        }
        if req.has(HAS_INVARIANT) {
            fill(&mut args[n..n + 7], INV);
            n += 7;
        }
        self.slots = i32::from(req.has(RETURNS));
        self.emit(CALL, 0, self.slots, &args[..n])
    }

    fn lower(&mut self, req: Request) -> Option<()> {
        match req.mode {
            HEADER => {
                self.slots = 10;
                for i in 0..10 {
                    self.emit(
                        LOAD,
                        BUFFER,
                        i + 1,
                        &[Const(req.binding), Const(0), Const(HEADER_START + i)],
                    )?;
                }
            }
            INVARIANT | WINDOW => self.base(req)?,
            ADDRESS => self.address(req)?,
            MEMBER => {
                let mut args = [Const(0); 9];
                args[0] = Const(req.binding);
                fill(&mut args[1..6], BASE);
                args[6] = Const(req.delta);
                let byte = matches!(req.kind, 12 | 14);
                let zero_bank = byte == req.has(GUARDED);
                let n = if zero_bank {
                    fill(&mut args[7..9], HDR);
                    9
                } else {
                    7
                };
                self.slots = 1;
                self.emit(CALL, 0, 1, &args[..n])?;
            }
            INLINE => {
                let count = match req.op {
                    LOAD => 0,
                    CAS => 2,
                    STORE | 3..=12 => 1,
                    _ => return None,
                };
                if !(2 + count..=8).contains(&req.sources) {
                    return None;
                }
                let offset = self.temp(SHR, &[LO, Const(2)])?;
                let mut args = [Const(req.binding), Const(0), offset, Const(0), Const(0)];
                fill(
                    &mut args[3..3 + count as usize],
                    SOURCE - req.sources + count,
                );
                self.emit(req.op, BUFFER, -1, &args[..3 + count as usize])?;
            }
            HELPER => self.helper(req)?,
            OFFSET => {
                self.slots = 1;
                if req.has(UNALIGNED) {
                    let base = self.temp(AND, &[HI, Const(req.delta.wrapping_neg())])?;
                    self.emit(SUB, 0, 1, &[LO, base])?;
                } else {
                    self.emit(ADD, 0, 1, &[LO, Const(req.delta)])?;
                }
            }
            _ => return None,
        }
        self.words[0] = self.slots;
        Some(())
    }
}

fn fill(words: &mut [Value], start: i32) {
    for (i, word) in words.iter_mut().enumerate() {
        *word = Slot(start - i as i32);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_gmem_lower(
    input: *const Request,
    size: i32,
    output: *mut i32,
    cap: i32,
) -> i32 {
    if input.is_null() || output.is_null() || size != 20 || cap <= 0 {
        return -1;
    }
    let req = unsafe { input.read_unaligned() };
    let words = unsafe { core::slice::from_raw_parts_mut(output, cap as usize) };
    lower(req, words).map_or(-1, |n| n as i32)
}

pub(crate) fn lower(req: Request, words: &mut [i32]) -> Option<usize> {
    if words.is_empty() {
        return None;
    }
    let mut plan = Plan {
        words,
        n: 1,
        slots: 0,
    };
    plan.lower(req)?;
    Some(plan.n)
}

// The scan stops before a different vector group or an interfering memory
// operation. Unused load words can be missing. Stores must be contiguous.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_ryu_gmem_follow(
    op: i32,
    kind: i32,
    lanes: i32,
    group: i32,
    word: i32,
    target: i32,
    count: i32,
    expected_group: i32,
    expected_word: i32,
) -> i32 {
    if op == target
        && kind == GLOBAL
        && lanes == count
        && group == expected_group
        && (if target == LOAD {
            word > 0
        } else {
            word == expected_word
        })
    {
        1
    } else if lanes != 0 || kind != 0 || matches!(op, CALL | BARRIER | MEMORY_BARRIER | 3..=12) {
        -1
    } else {
        0
    }
}

const CONSTANT: i32 = 1;
const CBUF: i32 = 2;
const SSA: i32 = 4;
const SHARED: i32 = 8;

// C0's acceleration-structure region contains plain addresses. C1 may
// contain embedded literals. Neither is a storage descriptor in that case.
fn descriptor(ty: i32, word: u32, embedded: bool) -> bool {
    ty == CBUF
        && match word >> 27 {
            0 => word < 0x900 / 4,
            1 => !embedded,
            _ => true,
        }
}

// Prefer driver entries and pushed addresses, then the most recent (second)
// source. Check 64-bit alignment after selecting the operand, never by
// falling back to the other source when the selected word is odd.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_ryu_gmem_descriptor(
    ty1: i32,
    a: u32,
    ty2: i32,
    b: u32,
    embedded: i32,
) -> i32 {
    let second = descriptor(ty2, b, embedded != 0);
    let priority = |word: u32| matches!(word >> 27, 0 | 24);
    if descriptor(ty1, a, embedded != 0) && (!second || priority(a) && !priority(b)) {
        i32::from(a & 1 == 0)
    } else if second && b & 1 == 0 {
        2
    } else {
        0
    }
}

// A shared-memory spill is keyed by the original byte expression rather
// than the distinct local produced by each shift to a word index.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_ryu_gmem_spill(
    kind: i32,
    offset: i32,
    shift: i32,
    base: i32,
    lhs: i32,
    rhs: i32,
) -> i32 {
    match kind {
        LOCAL if offset == CONSTANT => 1,
        SHARED if shift == 2 => match (lhs, rhs) {
            (CONSTANT, SSA) => 3,
            (SSA, CONSTANT) => 4,
            _ if base == SSA => 2,
            // Preserve the out operand even when this expression cannot be keyed.
            _ => -2,
        },
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(req: &Request) -> Vec<i32> {
        let mut words = [0; 128];
        let len = unsafe { feo_ryu_gmem_lower(req, 20, words.as_mut_ptr(), 128) };
        assert!((1..=128).contains(&len));
        assert_eq!(
            unsafe { feo_ryu_gmem_lower(req, 20, words.as_mut_ptr(), len - 1) },
            -1
        );
        words[..len as usize].to_vec()
    }

    // Interpret the emitted arithmetic independently of the managed IR.
    fn evaluate(req: &Request, lo: u32, hi: u32, dynamic: u32) -> (u64, u32) {
        let words = plan(req);
        let mut values = [0u32; 33];
        let mut pos = 1;
        while pos < words.len() {
            let (code, dst) = (words[pos], words[pos + 1] as usize);
            pos += 2;
            let mut args = [0u32; 3];
            for arg in &mut args[..(code >> 16) as usize] {
                let id = words[pos];
                pos += 1;
                *arg = match id {
                    -1 => lo,
                    -2 => hi,
                    -3 => dynamic,
                    0 => {
                        pos += 1;
                        words[pos - 1] as u32
                    }
                    i => values[i as usize],
                };
            }
            let [a, b, c] = args;
            values[dst] = match code & 255 {
                0 => a,
                ADD => a.wrapping_add(b),
                SHL => a << b,
                SHR => a >> b,
                AND => a & b,
                OR => a | b,
                LT => u32::from(a < b),
                LE => u32::from(a <= b),
                SELECT => {
                    if a == 0 {
                        c
                    } else {
                        b
                    }
                }
                op => panic!("unexpected address instruction {op}"),
            };
        }
        (
            u64::from(values[1]) | (u64::from(values[2]) << 32),
            values[3],
        )
    }

    #[test]
    fn address_carry_mask_reconstruction_and_wrap_guard() {
        for i in 0..1024_i32 {
            let lo = u32::MAX - (i as u32 * 3);
            let hi = if i & ZERO_HIGH != 0 { 0 } else { 0xffdd_4321 };
            let dynamic = u32::MAX - (i as u32 % 96);
            let req = Request {
                mode: ADDRESS,
                flags: i & 7,
                mask: if i & 8 == 0 { -1 } else { -16 },
                min: i % 19,
                max: i % 19 + i % 71,
                end: i % 19 + i % 71 + 4,
                ..Request::default()
            };
            let mut base = u64::from(lo) | (u64::from(hi) << 32);
            if i & RECONSTRUCT != 0 {
                base = (base << 4) & ((1 << 49) - 1);
            }
            let mut offset = req.min as u32;
            if i & DYNAMIC != 0 {
                offset = offset.wrapping_add(dynamic & req.mask as u32);
            }
            let span = (i % 71) as u32;
            let limit = if offset.checked_add(span).is_none() {
                0
            } else {
                span + 4
            };
            assert_eq!(
                evaluate(&req, lo, hi, dynamic),
                (base.wrapping_add(offset as u64), limit)
            );
        }
    }

    #[test]
    fn helpers_preserve_header_lanes_and_fast_base_order() {
        for i in 0..256 {
            let req = Request {
                mode: HELPER,
                op: STORE,
                binding: i,
                sources: 3,
                followers: 1 + 2 * (i & 1),
                flags: HAS_HEADER | HAS_INVARIANT,
                ..Request::default()
            };
            let words = plan(&req);
            assert_eq!(&words[3..8], &[0, i, SOURCE, SOURCE - 1, SOURCE - 2]);
            let n = req.followers as usize;
            for j in 0..n {
                assert_eq!(words[8 + j], FOLLOWER - j as i32);
            }
            for j in 0..17 {
                assert_eq!(words[8 + n + j], HDR - j as i32);
            }
            for mode in [HEADER, INVARIANT, WINDOW, MEMBER, INLINE, OFFSET] {
                let code = plan(&Request { mode, ..req });
                assert!(code[0] <= 32);
            }
        }
    }

    #[test]
    fn descriptor_priorities_and_vector_boundaries() {
        let push = 24 << 27;
        let constants = 1 << 27;
        for offset in 0..1024 {
            let valid = i32::from(offset % 2 == 0);
            assert_eq!(
                feo_ryu_gmem_descriptor(CBUF, push | offset, CBUF, constants, 0),
                valid
            );
            assert_eq!(
                feo_ryu_gmem_descriptor(CBUF, constants, CBUF, offset, 1),
                if offset < 576 { 2 * valid } else { 0 }
            );
            assert_eq!(feo_ryu_gmem_descriptor(CBUF, offset, CBUF, push, 0), 2);
            assert_eq!(feo_ryu_gmem_spill(SHARED, SSA, 2, SSA, CONSTANT, SSA), 3);
            assert_eq!(feo_ryu_gmem_spill(SHARED, SSA, 2, SSA, SSA, CONSTANT), 4);
            assert_eq!(feo_ryu_gmem_spill(LOCAL, CONSTANT, -1, 0, 0, 0), 1);
            let group = offset as i32;
            for op in [LOAD, STORE] {
                let scan = |word, g| feo_ryu_gmem_follow(op, GLOBAL, 4, g, word, op, 4, group, 1);
                assert_eq!(scan(1, group), 1);
                assert_eq!(scan(2, group), if op == LOAD { 1 } else { -1 });
                assert_eq!(scan(1, group + 1), -1);
            }
        }
    }
}
