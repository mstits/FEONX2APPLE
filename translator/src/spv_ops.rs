// SPDX-License-Identifier: MIT
//! Static SPIR-V lowering sequences derived from Ryujinx's
//! CodeGen/Spirv/Instructions.cs. Copyright (c) Ryujinx Team and Contributors
//! and copyright (c) 2026 seedds. The backend reads this immutable table
//! directly using the pinned IR and Khronos enum assignments.

const IR_COUNT: usize = 142;
const CAPACITY: usize = 160;
const BOOL: u16 = 2;
const F32: u16 = 3;
const F64: u16 = 4;
const S32: u16 = 5;
const U32: u16 = 6;
const V2: u16 = 1 << 8;
const V4: u16 = 3 << 8;

// These steps obtain types, constants, and existing IR objects from the
// code generator. They never represent SPIR-V opcodes on the wire.
const SOURCE: i16 = -1;
const TYPE: i16 = -2;
const FLOAT_TYPE: i16 = -3;
const PAIR_TYPE: i16 = -4;
const INTEGER: i16 = -5;
const FLOAT: i16 = -6;
const COMPOSITE: i16 = -7;
const EXTRACT: i16 = -8;
const LANE: i16 = -9;
const CAPABILITY: i16 = -10;

const INTERLOCK: u8 = 1;
const CHECK_DIVERGENCE: u8 = 2;
const DEVICE: u16 = 1;
const WORKGROUP: u16 = 2;
const SUBGROUP: u16 = 3;
const WORKGROUP_ACQ_REL: u16 = 0x100 | 8;
const MEMORY_ACQ_REL: u16 = WORKGROUP_ACQ_REL | 0x800 | 0x400 | 0x40;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) start: u8,
    pub(crate) count: u8,
    pub(crate) result: u8,
    pub(crate) guard: u8,
}

// Positive opcodes emit SPIR-V. The low byte of data names the result type
// slot (0 for a side effect), the high byte selects a GLSL.std.450 operation.
// Negative opcodes request objects from the code generator. Each step's
// result occupies its one-based slot in this invocation, including recursive
// source generation. Zero terminates the input list.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) op: i16,
    pub(crate) data: u16,
    pub(crate) args: [u8; 4],
}

const fn step(op: i16, data: u16, args: [u8; 4]) -> Step {
    Step { op, data, args }
}

const fn simple(op: i16, data: u16) -> Step {
    step(op, data, [0; 4])
}

const fn source(ty: u16, index: u8) -> Step {
    step(SOURCE, ty, [index, 0, 0, 0])
}

const fn ty(ty: u16) -> Step {
    simple(TYPE, ty)
}

const fn integer(bits: u16) -> Step {
    simple(INTEGER, bits)
}

const fn binary(op: i16, ty: u16, a: u8, b: u8) -> Step {
    step(op, ty, [a, b, 0, 0])
}

const fn glsl(number: u16, ty: u16, a: u8, b: u8, c: u8) -> Step {
    step(12, (number << 8) | ty, [a, b, c, 0])
}

const fn extract(ty: u16, vector: u8, fixed_high: bool) -> Step {
    step(EXTRACT, ty, [vector, fixed_high as u8, 0, 0])
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Templates {
    pub(crate) plans: [Plan; IR_COUNT],
    pub(crate) steps: [Step; CAPACITY],
}

struct Builder {
    table: Templates,
    next: usize,
}

impl Builder {
    // Compile-time validation keeps every scratch index and range bounded.
    const fn add(&mut self, ir: usize, result: u16, guard: u8, steps: &[Step]) {
        assert!(self.table.plans[ir].count == 0);
        assert!(!steps.is_empty() && steps.len() < 24 && result < 256);
        assert!(self.next + steps.len() <= CAPACITY && CAPACITY <= 256);
        self.table.plans[ir] = Plan {
            start: self.next as u8,
            count: steps.len() as u8,
            result: result as u8,
            guard,
        };
        let mut i = 0;
        while i < steps.len() {
            let action = steps[i];
            if (action.op > 0 && action.data != 0) || matches!(action.op, COMPOSITE | EXTRACT) {
                let type_slot = (action.data & 255) as usize;
                assert!(type_slot > 0 && type_slot <= i);
                assert!(matches!(
                    steps[type_slot - 1].op,
                    TYPE | FLOAT_TYPE | PAIR_TYPE
                ));
            }
            if action.op != SOURCE {
                let mut j = 0;
                while j < 4 {
                    assert!(action.args[j] as usize <= i);
                    j += 1;
                }
            }
            self.table.steps[self.next] = action;
            self.next += 1;
            i += 1;
        }
    }

    const fn shuffle(&mut self, ir: usize, opcode: i16, quad: bool) {
        if quad {
            self.add(
                ir,
                F32,
                0,
                &[
                    simple(CAPABILITY, 68), // GroupNonUniformQuad
                    source(F32, 0),
                    source(U32, 1),
                    ty(F32),
                    integer(SUBGROUP),
                    step(opcode, 4, [5, 2, 3, 0]),
                ],
            );
        } else {
            self.add(
                ir,
                F32,
                0,
                &[
                    source(F32, 0),
                    source(U32, 1),
                    ty(F32),
                    integer(SUBGROUP),
                    step(opcode, 3, [4, 1, 2, 0]),
                ],
            );
        }
    }

    const fn vote(&mut self, ir: usize, opcode: i16) {
        self.add(
            ir,
            BOOL,
            0,
            &[
                integer(SUBGROUP),
                ty(BOOL),
                source(BOOL, 0),
                binary(opcode, 2, 1, 3),
            ],
        );
    }

    const fn multiply_high(&mut self, ir: usize, opcode: i16, scalar: u16) {
        self.add(
            ir,
            scalar,
            0,
            &[
                simple(PAIR_TYPE, scalar), // struct { low, high }
                source(scalar, 0),
                source(scalar, 1),
                binary(opcode, 1, 2, 3),
                ty(scalar),
                extract(5, 4, true),
            ],
        );
    }

    const fn pack(&mut self, ir: usize, scalar: u16, packed: u16, number: u16) {
        self.add(
            ir,
            packed,
            0,
            &[
                source(scalar, 0),
                source(scalar, 1),
                ty(V2 | scalar),
                binary(80, 3, 1, 2), // CompositeConstruct
                ty(packed),
                glsl(number, 5, 4, 0, 0),
            ],
        );
    }

    const fn unpack(&mut self, ir: usize, packed: u16, scalar: u16, number: u16) {
        self.add(
            ir,
            scalar,
            0,
            &[
                source(packed, 0),
                ty(V2 | scalar),
                glsl(number, 2, 1, 0, 0),
                ty(scalar),
                extract(4, 3, false),
            ],
        );
    }

    const fn barrier(&mut self, ir: usize, scope: u16, control: bool, guard: u8) {
        if control {
            self.add(
                ir,
                0,
                guard,
                &[
                    integer(scope),
                    integer(WORKGROUP_ACQ_REL),
                    step(224, 0, [1, 1, 2, 0]),
                ],
            );
        } else {
            self.add(
                ir,
                0,
                guard,
                &[
                    integer(scope),
                    integer(MEMORY_ACQ_REL),
                    binary(225, 0, 1, 2),
                ],
            );
        }
    }
}

const fn compile() -> Templates {
    let mut b = Builder {
        next: 0,
        table: Templates {
            plans: [Plan {
                start: 0,
                count: 0,
                result: 0,
                guard: 0,
            }; IR_COUNT],
            steps: [simple(0, 0); CAPACITY],
        },
    };
    // Preserve type, constant and source evaluation order. It determines IDs
    // even for objects which the module subsequently interns.
    b.add(
        13,
        U32,
        0,
        &[
            ty(V4 | U32),
            integer(SUBGROUP),
            source(BOOL, 0),
            binary(339, 1, 2, 3),
            ty(U32),
            extract(5, 4, false), // Ballot
        ],
    );
    b.barrier(14, WORKGROUP, true, CHECK_DIVERGENCE);
    b.add(31, 0, 0, &[simple(0, 0)]); // Comment
    b.add(57, 0, 0, &[simple(252, 0)]); // Kill
    b.add(59, 0, 0, &[simple(218, 0)]); // EmitVertex
    b.add(60, 0, 0, &[simple(219, 0)]); // EndPrimitive
    b.add(62, 0, INTERLOCK, &[simple(5364, 0)]);
    b.add(63, 0, INTERLOCK, &[simple(5365, 0)]);

    // Round each source to FP16 before the fused operation, then widen once.
    b.add(
        69,
        F32,
        0,
        &[
            simple(CAPABILITY, 9),
            simple(FLOAT_TYPE, 16), // Float16 capability and type
            source(F32, 0),
            binary(115, 2, 3, 0),
            source(F32, 1),
            binary(115, 2, 5, 0),
            source(F32, 2),
            binary(115, 2, 7, 0),
            glsl(50, 2, 4, 6, 8),
            ty(F32),
            binary(115, 10, 9, 0),
        ],
    );
    b.barrier(74, WORKGROUP, false, 0);
    b.barrier(91, DEVICE, false, 0);
    b.multiply_high(96, 152, S32);
    b.multiply_high(97, 151, U32);
    b.pack(99, U32, F64, 59);
    b.pack(100, F32, U32, 58);
    b.shuffle(107, 345, false);
    b.shuffle(108, 348, false);
    b.shuffle(109, 347, false);
    b.shuffle(110, 346, false);

    // SwizzleAdd. Select x+y, y-x, x-y or y from two sign tables. The lane
    // picks a pair of bits from the mask. Keep the two products separate.
    b.add(
        115,
        F32,
        0,
        &[
            source(F32, 0),
            source(F32, 1),
            source(U32, 2),
            ty(V4 | F32),
            simple(FLOAT, 1),
            simple(FLOAT, u16::MAX),
            simple(FLOAT, 0),
            step(COMPOSITE, 4, [5, 6, 5, 7]),
            step(COMPOSITE, 4, [5, 5, 6, 5]),
            integer(3),
            simple(LANE, 0), // SubgroupLaneId
            ty(U32),
            binary(199, 12, 11, 10),
            integer(1),
            binary(196, 12, 13, 14),
            binary(194, 12, 3, 15),
            binary(199, 12, 16, 10),
            ty(F32),
            binary(77, 18, 8, 17),
            binary(77, 18, 9, 17),
            binary(133, 18, 1, 19),
            binary(133, 18, 2, 20),
            binary(129, 18, 21, 22),
        ],
    );
    b.unpack(120, F64, U32, 65);
    b.unpack(121, U32, F32, 62);
    b.vote(123, 334);
    b.vote(124, 336);
    b.vote(125, 335);
    b.barrier(127, SUBGROUP, true, 0);
    b.shuffle(134, 365, true);
    b.shuffle(135, 366, true);
    b.table
}

pub(crate) static TABLE: Templates = compile();

/// # Safety
/// A non-null output with matching byte count must be writable for one table.
/// The caller owns the copied table. The backend uses TABLE directly.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_ops(output: *mut Templates, bytes: i32) -> i32 {
    if output.is_null() || bytes != size_of::<Templates>() as i32 {
        return -1;
    }
    // SAFETY: the checked byte count spans all fields, with no padding.
    unsafe { output.write_unaligned(TABLE) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(ir: usize) -> &'static [Step] {
        let plan = TABLE.plans[ir];
        let start = plan.start as usize;
        &TABLE.steps[start..start + plan.count as usize]
    }

    #[test]
    fn managed_layout_and_size_checks() {
        assert_eq!(size_of::<Plan>(), 4);
        assert_eq!(size_of::<Step>(), 8);
        assert_eq!(size_of::<Templates>(), 1848);
        let mut buffer = [0xa5u8; 1850];
        let ptr = buffer[1..].as_mut_ptr().cast();
        // SAFETY: The destination holds a full table with a canary on each
        // side. Rejected sizes and null destinations must leave it untouched.
        unsafe {
            assert_eq!(feo_ryu_spv_ops(std::ptr::null_mut(), 1848), -1);
            for invalid in [-1, 0, 1847, 1849] {
                assert_eq!(feo_ryu_spv_ops(ptr, invalid), -1);
            }
            assert_eq!(buffer, [0xa5; 1850]);
            assert_eq!(feo_ryu_spv_ops(ptr, 1848), 0);
        }
        assert_eq!([buffer[0], buffer[1849]], [0xa5; 2]);
        // First ballot step requests a U32x4 type. Both hosts are little endian.
        assert_eq!(&buffer[53..57], &[0, 6, 6, 0]);
        assert_eq!(&buffer[569..577], &[254, 255, 6, 3, 0, 0, 0, 0]);
    }

    #[test]
    fn disjoint_ranges_and_ordered_operands() {
        let mut next = 0;
        let mut handled = vec![];
        for (index, plan) in TABLE.plans.iter().enumerate() {
            if plan.count == 0 {
                continue;
            }
            assert_eq!(plan.start as usize, next);
            next += plan.count as usize;
            handled.push(index);
            let mut source_index = 0;
            for action in steps(index) {
                if action.op == SOURCE {
                    assert_eq!(action.args, [source_index, 0, 0, 0]);
                    source_index += 1;
                } else if action.op > 0 {
                    assert_eq!(action.args[3], 0);
                    let count = action.args.partition_point(|&slot| slot != 0);
                    assert!(action.args[count..].iter().all(|&slot| slot == 0));
                    assert_eq!(action.data >> 8 != 0, action.op == 12);
                }
            }
        }
        assert_eq!(
            handled,
            [
                13, 14, 31, 57, 59, 60, 62, 63, 69, 74, 91, 96, 97, 99, 100, 107, 108, 109, 110,
                115, 120, 121, 123, 124, 125, 127, 134, 135,
            ]
        );
    }

    #[test]
    fn effects_guards_and_memory_order() {
        for (ir, scope, semantics, opcode, guard) in [
            (14, 2, 0x108, 224, 2),
            (127, 3, 0x108, 224, 0),
            (74, 2, 0xd48, 225, 0),
            (91, 1, 0xd48, 225, 0),
        ] {
            let s = steps(ir);
            assert_eq!(TABLE.plans[ir].guard, guard);
            assert_eq!(s[0], integer(scope));
            assert_eq!(s[1], integer(semantics));
            assert_eq!(s[2].op, opcode);
            assert_eq!(
                s[2].args,
                if opcode == 224 {
                    [1, 1, 2, 0]
                } else {
                    [1, 2, 0, 0]
                }
            );
        }
        for (ir, opcode) in [
            (31, 0),
            (57, 252),
            (59, 218),
            (60, 219),
            (62, 5364),
            (63, 5365),
        ] {
            assert_eq!(TABLE.plans[ir].guard, u8::from(ir >= 62));
            assert_eq!(steps(ir), [simple(opcode, 0)]);
        }
    }

    #[test]
    fn group_operations_pack_and_extract() {
        for (ir, op) in [
            (13, 339),
            (107, 345),
            (108, 348),
            (109, 347),
            (110, 346),
            (123, 334),
            (124, 336),
            (125, 335),
            (134, 365),
            (135, 366),
        ] {
            let s = steps(ir);
            assert_eq!(s[0] == simple(CAPABILITY, 68), ir >= 134);
            let group = s.iter().find(|item| item.op == op).unwrap();
            assert_eq!(s[group.args[0] as usize - 1], integer(3));
            assert_eq!(s[group.args[1] as usize - 1].args[0], 0);
        }
        for (ir, number) in [(69, 50), (99, 59), (100, 58), (120, 65), (121, 62)] {
            let glsl = steps(ir).iter().find(|item| item.op == 12).unwrap();
            assert_eq!(glsl.data >> 8, number);
        }
        for ir in [13, 96, 97, 120, 121] {
            let last = steps(ir).last().unwrap();
            assert_eq!(last.op, EXTRACT);
            assert_eq!(last.args[1], u8::from(matches!(ir, 96 | 97)));
        }
    }

    // Interpret the actual lookup tables and opcode operands independently of
    // the managed emitter. Every mask byte spans all four possible quad lanes.
    fn swizzle(x: f32, y: f32, mask: u32, lane: u32) -> f32 {
        let mut slots = [0u32; 24];
        let mut vectors = [[0u32; 4]; 24];
        for (i, step) in steps(115).iter().enumerate() {
            let [a, b, _, _] = step.args.map(usize::from);
            slots[i + 1] = match step.op {
                SOURCE => [x.to_bits(), y.to_bits(), mask][a],
                TYPE => 0,
                INTEGER => u32::from(step.data),
                FLOAT => f32::from(step.data as i16).to_bits(),
                LANE => lane,
                COMPOSITE => {
                    vectors[i + 1] = step.args.map(|idx| slots[idx as usize]);
                    0
                }
                199 => slots[a] & slots[b],
                196 => slots[a] << slots[b],
                194 => slots[a] >> slots[b],
                77 => vectors[a][slots[b] as usize],
                133 => (f32::from_bits(slots[a]) * f32::from_bits(slots[b])).to_bits(),
                129 => (f32::from_bits(slots[a]) + f32::from_bits(slots[b])).to_bits(),
                op => panic!("unexpected swizzle opcode {op}"),
            }
        }
        f32::from_bits(slots[TABLE.plans[115].count as usize])
    }

    #[test]
    fn all_swizzle_masks_and_lanes() {
        for mask in 0..=255 {
            for lane in 0..32 {
                let x = 1.25 + lane as f32;
                let y = -2.5 - mask as f32;
                let expected = [x + y, y - x, x - y, y];
                let select = (mask >> (2 * (lane % 4))) & 3;
                assert_eq!(
                    swizzle(x, y, 0xdead_be00 | mask, lane),
                    expected[select as usize]
                );
            }
        }
    }
}
