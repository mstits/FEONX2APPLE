// SPDX-License-Identifier: MIT
//! SPIR-V lowering for bounded and sparse storage. Based on Ryujinx's
//! CodeGen/Spirv/Instructions.cs, copyright Ryujinx Team and Contributors
//! and copyright (c) 2026 seedds. Shared by the native code generator.
//! Keep sparse accesses in separate functions so hundreds of accesses
//! cannot turn into a chain of diamonds in Metal's loop optimizer.

const PROGRAMS: usize = 33;
pub(crate) const SIZE: usize = 56;
pub(crate) const BASE: u8 = 8;

// Positive opcodes use the pinned SPIR-V grammar. Negative ones obtain
// context-dependent objects (types, constants, AST sources and helpers).
pub(crate) const TYPE: i16 = -1;
pub(crate) const VECTOR: i16 = -2;
pub(crate) const POINTER: i16 = -3;
pub(crate) const LITERAL: i16 = -4;
pub(crate) const CONSTANT_64: i16 = -5;
pub(crate) const ZERO: i16 = -6;
pub(crate) const INDEX: i16 = -7;
pub(crate) const SOURCE: i16 = -8;
pub(crate) const AS_BITS: i16 = -9;
pub(crate) const HELPER: i16 = -10;
pub(crate) const ADD_LABEL: i16 = -11;
pub(crate) const ATOMIC: i16 = -12;
pub(crate) const EXPORT: i16 = -13;

pub(crate) const CONSTANT_COMPOSITE: i16 = 44;
const PARAMETER: i16 = 55;
const END: i16 = 56;
const CALL: i16 = 57;
pub(crate) const LOAD: i16 = 61;
pub(crate) const STORE: i16 = 62;
const CHAIN: i16 = 65;
const DYNAMIC_EXTRACT: i16 = 77;
const CONSTRUCT: i16 = 80;
pub(crate) const EXTRACT: i16 = 81;
const EXTEND: i16 = 113;
const TO_POINTER: i16 = 120;
const BITCAST: i16 = 124;
const ADD: i16 = 128;
const AND: i16 = 167;
const NOT: i16 = 168;
const SELECT: i16 = 169;
const NOT_EQUAL: i16 = 171;
const LESS: i16 = 176;
const SHR: i16 = 194;
const SHL: i16 = 196;
const BIT_OR: i16 = 197;
const BIT_AND: i16 = 199;
const PHI: i16 = 245;
pub(crate) const MERGE: i16 = 247;
pub(crate) const LABEL: i16 = 248;
const BRANCH: i16 = 249;
const CONDITIONAL: i16 = 250;
const RETURN: i16 = 253;
const RETURN_VALUE: i16 = 254;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Step {
    pub(crate) op: i16,
    pub(crate) ty: u8,
    pub(crate) args: [u8; 5],
}
const EMPTY: Step = Step {
    op: 0,
    ty: 0,
    args: [0; 5],
};
type Program = [Step; SIZE];
type Programs = [Program; PROGRAMS];

// Slots 1..7 are arguments. Results occupy consecutive slots starting at
// BASE, including effect instructions. Slot zero is always the null ID.
struct Builder {
    code: Program,
    len: usize,
}

impl Builder {
    const fn new() -> Self {
        Self {
            code: [EMPTY; SIZE],
            len: 0,
        }
    }

    const fn emit<const N: usize>(&mut self, op: i16, ty: u8, operands: [u8; N]) -> u8 {
        let dst = BASE + self.len as u8;
        assert!(N <= 5 && ty < dst && self.len + 1 < SIZE);
        let mut args = [0; 5];
        let mut i = 0;
        while i < N {
            args[i] = operands[i];
            i += 1;
        }
        self.code[self.len] = Step { op, ty, args };
        self.len += 1;
        dst
    }

    const fn label(&mut self) -> u8 {
        self.emit(LABEL, 0, [])
    }

    const fn enter(&mut self, label: u8) {
        self.emit(ADD_LABEL, 0, [label]);
    }

    const fn choose(&mut self, test: u8, yes: u8, no: u8, merge: u8) {
        self.emit(MERGE, 0, [merge]);
        self.emit(CONDITIONAL, 0, [test, yes, no]);
        self.enter(yes);
    }

    const fn uint(&mut self, ty: u8, literal: u16) -> u8 {
        self.emit(LITERAL, ty, literal.to_le_bytes())
    }

    const fn physical(&mut self, element: u8, address: u8) -> u8 {
        let ptr = self.emit(POINTER, element, [1]);
        self.emit(TO_POINTER, ptr, [address])
    }
}

// Helper arguments are u32, u64, bool, uvec4 and a u64 zero. Preserve
// declaration order, including the physical pointer type before the add.
const fn sparse(kind: u8) -> Program {
    let mut p = Builder::new();
    let direct = if kind == 1 {
        p.emit(PARAMETER, 3, [])
    } else {
        0
    };
    let index = p.emit(PARAMETER, 1, []);
    let meta = p.emit(PARAMETER, 4, []);
    let value = if kind != 0 {
        p.emit(PARAMETER, 1, [])
    } else {
        0
    };
    let entry = p.label();
    p.enter(entry);
    let outside = if kind == 1 {
        p.emit(NOT, 3, [direct])
    } else {
        0
    };
    let extent = p.emit(EXTRACT, 1, [meta, 3]);
    let mut eligible = p.emit(LESS, 3, [index, extent]);
    if kind == 1 {
        eligible = p.emit(AND, 3, [outside, eligible]);
    }
    let lookup = p.label();
    let hit = if kind != 0 { p.label() } else { 0 };
    let inner = if kind != 0 { p.label() } else { 0 };
    let exit = p.label();
    p.choose(eligible, lookup, exit, exit);

    // 4 KiB pages hold 1024 words. Each page table entry is 8 bytes.
    let offset = p.emit(EXTRACT, 1, [meta, 2]);
    let word = p.emit(ADD, 1, [index, offset]);
    let pair = p.emit(VECTOR, 1, [2]);
    let lo = p.emit(EXTRACT, 1, [meta, 0]);
    let hi = p.emit(EXTRACT, 1, [meta, 1]);
    let address = p.emit(CONSTRUCT, pair, [lo, hi]);
    let table = p.emit(BITCAST, 2, [address]);
    let ten = p.uint(1, 10);
    let page = p.emit(SHR, 1, [word, ten]);
    let wide = p.emit(EXTEND, 2, [page]);
    let three = p.uint(1, 3);
    let bytes = p.emit(SHL, 2, [wide, three]);
    let pointer = p.emit(POINTER, 2, [1]);
    let address = p.emit(ADD, 2, [table, bytes]);
    let element = p.emit(TO_POINTER, pointer, [address]);
    let base = p.emit(LOAD, 2, [element, 0, 8]);
    let mask = p.uint(1, 1023);
    let local = p.emit(BIT_AND, 1, [word, mask]);
    let two = p.uint(1, 2);
    let offset = p.emit(SHL, 1, [local, two]);
    let mapped = p.emit(NOT_EQUAL, 3, [base, 5]);
    if kind == 0 {
        let wide = p.emit(EXTEND, 2, [offset]);
        let address = p.emit(ADD, 2, [base, wide]);
        let result = p.emit(SELECT, 2, [mapped, address, 5]);
        p.emit(RETURN_VALUE, 0, [result]);
        p.enter(exit);
        p.emit(RETURN_VALUE, 0, [5]);
    } else {
        p.choose(mapped, hit, inner, inner);
        let pointer = p.emit(POINTER, 1, [1]);
        let wide = p.emit(EXTEND, 2, [offset]);
        let address = p.emit(ADD, 2, [base, wide]);
        let element = p.emit(TO_POINTER, pointer, [address]);
        if kind == 1 {
            let loaded = p.emit(LOAD, 1, [element, 0, 4]);
            p.emit(RETURN_VALUE, 0, [loaded]);
        } else {
            p.emit(STORE, 0, [element, value, 4]);
            p.emit(BRANCH, 0, [inner]);
        }
        p.enter(inner);
        p.emit(BRANCH, 0, [exit]);
        p.enter(exit);
        if kind == 1 {
            p.emit(RETURN_VALUE, 0, [value]);
        } else {
            p.emit(RETURN, 0, []);
        }
    }
    p.emit(END, 0, []);
    p.code
}

// A table entry lives in one lane of a 4-word row. INDEX takes
// (stride, displacement, row/lane) applied to the host's table index.
const fn table_word(p: &mut Builder, stride: u8, displacement: u8) -> u8 {
    let pointer = p.emit(POINTER, 4, [0]);
    let zero = p.emit(INDEX, 5, [0, 0, 0]);
    let row = p.emit(INDEX, 5, [stride, displacement, 0]);
    let lane = p.emit(INDEX, 5, [stride, displacement, 1]);
    let element = p.emit(CHAIN, pointer, [1, zero, row, lane]);
    p.emit(LOAD, 4, [element])
}

// Slots 1/2 hold the lengths table and the storage buffer. The single
// unsigned comparison handles offsets either side of the bound address.
const fn storage(sparse: bool) -> Program {
    let mut p = Builder::new();
    let before = table_word(&mut p, 2, 0);
    let total = table_word(&mut p, 2, 1);
    let index = p.emit(SOURCE, 0, [2]);
    let boolean = p.emit(TYPE, 0, [2]);
    let unsigned = p.emit(BITCAST, 4, [index]);
    let relative = p.emit(ADD, 4, [unsigned, before]);
    let valid = p.emit(LESS, boolean, [relative, total]);
    let ty = p.emit(TYPE, 0, [0]);
    let pointer = p.emit(POINTER, ty, [0]);
    let field = p.emit(SOURCE, 0, [1]);
    let zero = p.emit(INDEX, 5, [0, 0, 0]);
    let selected = p.emit(SELECT, 5, [valid, index, zero]);
    let ptr = p.emit(CHAIN, pointer, [2, field, selected]);
    let (meta, offset) = if sparse {
        let vector = p.emit(VECTOR, 4, [4]);
        let pointer = p.emit(POINTER, vector, [0]);
        let zero = p.emit(INDEX, 5, [0, 0, 0]);
        let row = p.emit(INDEX, 5, [1, 0, 2]);
        let element = p.emit(CHAIN, pointer, [1, zero, row]);
        let meta = p.emit(LOAD, vector, [element]);
        let offset = p.emit(BITCAST, 4, [index]);
        (meta, offset)
    } else {
        (0, 0)
    };
    p.emit(EXPORT, 0, [ptr, valid, meta, offset]);
    p.code
}

// Uniform sizes are rounded to 256 bytes. A known in-row component lets
// us compare rows directly without overflowing a word index.
const fn uniform(in_row: bool) -> Program {
    let mut p = Builder::new();
    let size = table_word(&mut p, 1, 0);
    let vec = p.emit(SOURCE, 0, [2]);
    let elem = p.emit(SOURCE, 0, [3]);
    let row = p.emit(BITCAST, 4, [vec]);
    let shift = p.uint(4, if in_row { 4 } else { 2 });
    let limit = p.emit(SHR, 4, [size, shift]);
    let word = if in_row {
        row
    } else {
        let scaled = p.emit(SHL, 4, [row, shift]);
        let index = p.emit(BITCAST, 4, [elem]);
        p.emit(BIT_OR, 4, [scaled, index])
    };
    let boolean = p.emit(TYPE, 0, [2]);
    let valid = p.emit(LESS, boolean, [word, limit]);
    let pointer = p.emit(POINTER, 3, [0]);
    let field = p.emit(SOURCE, 0, [1]);
    let zero = p.emit(INDEX, 5, [0, 0, 0]);
    let selected = p.emit(SELECT, 5, [valid, vec, zero]);
    let ptr = p.emit(CHAIN, pointer, [2, field, selected, elem]);
    let zero = p.emit(ZERO, 3, [1]);
    let value = p.emit(LOAD, 3, [ptr]);
    p.emit(SELECT, 3, [valid, value, zero]);
    p.code
}

// The pointer plan exports slots 1..4 (pointer, validity, metadata and
// index). The caller puts the element type and store value in 5/6.
const fn access(store: bool, sparse: bool) -> Program {
    let mut p = Builder::new();
    if store {
        let valid = p.label();
        let merge = p.label();
        let miss = if sparse { p.label() } else { merge };
        p.choose(2, valid, miss, merge);
        p.emit(STORE, 0, [1, 6]);
        p.emit(BRANCH, 0, [merge]);
        if sparse {
            p.enter(miss);
            let bits = p.emit(AS_BITS, 0, [6]);
            let void = p.emit(TYPE, 0, [1]);
            let func = p.emit(HELPER, 0, [2]);
            p.emit(CALL, void, [func, 4, 3, bits]);
            p.emit(BRANCH, 0, [merge]);
        }
        p.enter(merge);
    } else {
        let zero = p.emit(ZERO, 5, []);
        let direct = p.emit(LOAD, 5, [1]);
        let value = p.emit(SELECT, 5, [2, direct, zero]);
        if sparse {
            let bits = p.emit(AS_BITS, 0, [value]);
            let u32_ty = p.emit(TYPE, 0, [6]);
            let func = p.emit(HELPER, 0, [1]);
            let loaded = p.emit(CALL, u32_ty, [func, 2, 4, 3, bits]);
            p.emit(AS_BITS, 5, [loaded]);
        }
    }
    p.code
}

const fn atomic(bounded: bool, sparse: bool) -> Program {
    let mut p = Builder::new();
    // Slots 5..7 carry scope, memory semantics and result type.
    if !bounded {
        p.emit(ATOMIC, 7, [1]);
        return p.code;
    }
    let ty = p.emit(TYPE, 0, [0]);
    let zero = p.emit(ZERO, ty, [2]);
    let valid = p.label();
    let invalid = p.label();
    let merge = p.label();
    p.choose(2, valid, invalid, merge);
    let result = p.emit(ATOMIC, 7, [1]);
    p.emit(BRANCH, 0, [merge]);
    p.enter(invalid);
    let (fallback, from) = if sparse {
        let u64_ty = p.emit(TYPE, 0, [7]);
        let func = p.emit(HELPER, 0, [0]);
        let address = p.emit(CALL, u64_ty, [func, 4, 3]);
        let boolean = p.emit(TYPE, 0, [2]);
        let null = p.emit(CONSTANT_64, u64_ty, []);
        let mapped = p.emit(NOT_EQUAL, boolean, [address, null]);
        let hit = p.label();
        let miss = p.label();
        let join = p.label();
        p.choose(mapped, hit, miss, join);
        let ptr = p.physical(ty, address);
        let sparse_result = p.emit(ATOMIC, 7, [ptr]);
        p.emit(BRANCH, 0, [join]);
        p.enter(miss);
        p.emit(BRANCH, 0, [join]);
        p.enter(join);
        (p.emit(PHI, ty, [sparse_result, hit, zero, miss]), join)
    } else {
        (zero, invalid)
    };
    p.emit(BRANCH, 0, [merge]);
    p.enter(merge);
    p.emit(PHI, ty, [result, valid, fallback, from]);
    p.code
}

// Physical addresses arrive as low/high words. Vector loads supply the
// requested vector type in slot 1. Scalar callers need the pointer itself
// for loads, stores and atomics and may request a word-aligned address.
const fn physical(offset: bool, mask: bool, alignment: u8) -> Program {
    let mut p = Builder::new();
    let wide = p.emit(TYPE, 0, [7]);
    let word = p.emit(TYPE, 0, [6]);
    let pair = p.emit(VECTOR, word, [2]);
    let lo = p.emit(SOURCE, 0, [0, 1]);
    let hi = p.emit(SOURCE, 0, [1, 1]);
    let words = p.emit(CONSTRUCT, pair, [lo, hi]);
    let mut address = p.emit(BITCAST, wide, [words]);
    if offset {
        let byte = p.emit(SOURCE, 0, [if alignment == 0 { 2 } else { 4 }, 1]);
        let bytes = p.emit(EXTEND, wide, [byte]);
        address = p.emit(ADD, wide, [address, bytes]);
        if mask {
            let mask = p.emit(CONSTANT_64, wide, [1]);
            address = p.emit(BIT_AND, wide, [address, mask]);
        }
    }
    let element = if alignment == 0 { word } else { 1 };
    let pointer = p.physical(element, address);
    if alignment != 0 {
        p.emit(LOAD, element, [pointer, 0, alignment]);
    }
    p.code
}

const fn direct(store: bool, alignment: u8) -> Program {
    let mut p = Builder::new();
    if store {
        p.emit(STORE, 0, [1, 2, alignment]);
    } else {
        p.emit(LOAD, 2, [1, 0, alignment]);
    }
    p.code
}

// Fragment inputs remain independent variables. A constant component
// uses a scalar pointer, a dynamic component extracts from the loaded
// vector. For dynamic locations the caller joins per-case values first.
const fn fragment(mode: u8) -> Program {
    let mut p = Builder::new();
    if mode == 0 {
        let pointer = p.emit(POINTER, 1, [2]);
        let lane = p.emit(INDEX, 3, [1, 0, 3]);
        let ptr = p.emit(CHAIN, pointer, [4, lane]);
        p.emit(LOAD, 1, [ptr]);
    } else if mode <= 2 {
        let value = p.emit(LOAD, 2, [4]);
        if mode == 1 {
            let lane = p.emit(SOURCE, 0, [2]);
            p.emit(DYNAMIC_EXTRACT, 1, [value, lane]);
        }
    } else {
        let zero = p.emit(ZERO, 1, []);
        if mode == 4 {
            p.emit(CONSTANT_COMPOSITE, 2, [zero, zero, zero, zero]);
        }
    }
    p.code
}

// Ordinary access chains have up to three indices. Resolve their AST
// sources left to right before requesting the pointer type, since type
// lookup itself may consume a fresh ID in the generator.
const fn chain(count: u8) -> Program {
    let mut p = Builder::new();
    let a = p.emit(SOURCE, 0, [0, 2]);
    let b = if count >= 2 {
        p.emit(SOURCE, 0, [1, 2])
    } else {
        0
    };
    let c = if count >= 3 {
        p.emit(SOURCE, 0, [2, 2])
    } else {
        0
    };
    let ty = p.emit(TYPE, 0, [0]);
    let pointer = p.emit(POINTER, ty, [3]);
    p.emit(CHAIN, pointer, [1, a, b, c]);
    p.code
}

pub(crate) static TABLE: Programs = [
    sparse(0),
    sparse(1),
    sparse(2),
    storage(false),
    storage(true),
    uniform(false),
    uniform(true),
    access(false, false),
    access(false, true),
    access(true, false),
    access(true, true),
    atomic(false, false),
    atomic(true, false),
    atomic(true, true),
    physical(false, false, 0),
    physical(true, false, 0),
    physical(true, true, 0),
    physical(false, false, 4),
    physical(true, false, 4),
    physical(false, false, 16),
    physical(true, false, 16),
    direct(false, 0),
    direct(false, 4),
    direct(true, 0),
    direct(true, 4),
    fragment(0),
    fragment(1),
    fragment(2),
    fragment(3),
    fragment(4),
    chain(1),
    chain(2),
    chain(3),
];

/// # Safety
/// The caller supplies a writable byte range of the stated size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_store(output: *mut u8, bytes: i32) -> i32 {
    if output.is_null() || bytes != size_of::<Programs>() as i32 {
        return -1;
    }
    // SAFETY: Step is packed into exactly 8 initialized bytes with no padding.
    unsafe {
        std::ptr::copy_nonoverlapping(
            std::ptr::addr_of!(TABLE).cast(),
            output,
            size_of::<Programs>(),
        )
    };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(index: usize) -> &'static [Step] {
        let code = &TABLE[index];
        &code[..code.iter().position(|s| s.op == 0).unwrap()]
    }

    #[test]
    fn table_abi_and_rejected_sizes() {
        assert_eq!(size_of::<Step>(), 8);
        let size = 33 * 56 * 8;
        let mut bytes = vec![0xa5; size + 2];
        // SAFETY: unaligned storage includes both one-byte guard regions.
        unsafe {
            let dst = bytes.as_mut_ptr().add(1);
            assert_eq!(feo_ryu_spv_store(std::ptr::null_mut(), size as i32), -1);
            for invalid in [-1, 0, size as i32 - 1, size as i32 + 1] {
                assert_eq!(feo_ryu_spv_store(dst, invalid), -1);
            }
            assert!(bytes.iter().all(|b| *b == 0xa5));
            assert_eq!(feo_ryu_spv_store(dst, size as i32), 0);
        }
        assert_eq!(bytes[0], 0xa5);
        assert_eq!(bytes[size + 1], 0xa5);
        assert_eq!(bytes[1..9], [55, 0, 1, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn every_reference_is_local_and_every_label_bound_once() {
        for i in 0..PROGRAMS {
            let code = steps(i);
            assert!(!code.is_empty());
            let mut labels = [false; 64];
            let mut defined = [false; 64];
            for (slot, s) in code.iter().enumerate() {
                let dst = BASE as usize + slot;
                let references = match s.op {
                    TYPE | VECTOR | POINTER | LITERAL | CONSTANT_64 | ZERO | INDEX | SOURCE
                    | HELPER => 0,
                    EXTRACT | LOAD => 1,
                    STORE => 2,
                    _ => 5,
                };
                for &src in &s.args[..references] {
                    assert!(
                        (src as usize) < dst,
                        "forward reference in plan {i} at {slot}"
                    );
                }
                match s.op {
                    LABEL => labels[dst] = true,
                    ADD_LABEL => {
                        let label = s.args[0] as usize;
                        assert!(labels[label] && !defined[label]);
                        defined[label] = true;
                    }
                    BRANCH | MERGE => assert!(labels[s.args[0] as usize]),
                    CONDITIONAL => {
                        assert_eq!(code[slot - 1].op, MERGE);
                        assert!(labels[s.args[1] as usize] && labels[s.args[2] as usize]);
                    }
                    PHI => assert!(defined[s.args[1] as usize] && defined[s.args[3] as usize]),
                    _ => {}
                }
            }
            assert_eq!(labels, defined);
        }
    }

    #[test]
    fn sparse_page_math_and_alignment() {
        // Interpret the address arithmetic up to the first hit/miss test.
        // Include carry across the 32-bit word index and page boundaries.
        for kind in 0..3 {
            let code = steps(kind);
            let widths: Vec<_> = code
                .iter()
                .filter(|s| matches!(s.op, LOAD | STORE))
                .map(|s| s.args[2])
                .collect();
            assert_eq!(widths, if kind == 0 { vec![8] } else { vec![8, 4] });
            for i in 0..512u32 {
                let index = i.wrapping_mul(0x9e37_79b9);
                let bias = if i % 2 == 0 { u32::MAX - i } else { i * 1023 };
                let fields = [0x5a00 + i * 8, 2 + i, bias, u32::MAX];
                let word = index.wrapping_add(bias);
                let table = ((fields[1] as u64) << 32) | fields[0] as u64;
                let mut regs = [0u64; 64];
                let mut address = None;
                let mut offset = None;
                for (n, s) in code.iter().enumerate() {
                    let [a, b, ..] = s
                        .args
                        .map(|r| regs.get(r as usize).copied().unwrap_or_default());
                    regs[BASE as usize + n] = match s.op {
                        PARAMETER if s.ty == 1 => index as u64,
                        EXTRACT => fields[s.args[1] as usize] as u64,
                        LITERAL => u16::from_le_bytes([s.args[0], s.args[1]]) as u64,
                        CONSTRUCT => a | (b << 32),
                        BITCAST | EXTEND | TO_POINTER => a,
                        ADD if s.ty == 1 => (a as u32).wrapping_add(b as u32) as u64,
                        ADD => a + b,
                        SHR => a >> b,
                        SHL if s.ty == 1 => {
                            offset = Some(a << b);
                            a << b
                        }
                        SHL => a << b,
                        BIT_AND => a & b,
                        LOAD => {
                            address = Some(a);
                            0
                        }
                        NOT_EQUAL => break,
                        _ => 0,
                    };
                }
                assert_eq!(address, Some(table + 8 * u64::from(word / 1024)));
                assert_eq!(offset, Some(4 * u64::from(word % 1024)));
            }
        }
    }

    #[test]
    fn table_rows_and_metadata_use_the_same_host_slot() {
        for n in 0..256 {
            for i in 3..=6 {
                let slots: Vec<_> = steps(i)
                    .iter()
                    .filter(|s| s.op == INDEX)
                    .map(|s| {
                        let k = n * u32::from(s.args[0]) + u32::from(s.args[1]);
                        match s.args[2] {
                            0 => k / 4,
                            1 => k % 4,
                            2 => k,
                            _ => unreachable!(),
                        }
                    })
                    .collect();
                if i >= 5 {
                    assert_eq!(slots, [0, n / 4, n % 4, 0]);
                } else {
                    assert_eq!(
                        &slots[..7],
                        [0, n / 2, (2 * n) % 4, 0, n / 2, (2 * n + 1) % 4, 0]
                    );
                    if i == 4 {
                        assert_eq!(&slots[7..], [0, n]);
                    }
                }
            }
        }
    }
}
