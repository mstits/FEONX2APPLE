// SPDX-License-Identifier: MIT
//! Lower Ryujinx's ray IR to SPIR-V operations. Derived from RayQuery.cs,
//! copyright (c) Ryujinx Team and Contributors and (c) 2026 seedds.
//! Each row names its inputs by earlier row numbers, including forward
//! labels. The SPIR-V writer interns declarations and assigns actual IDs.
use std::{cell::Cell, mem::MaybeUninit, slice};

// Negative opcodes request objects from the shader context. Positive
// ones are the pinned Khronos opcodes, with result type first, or zero
// for effects. Initialization uses all seven operands plus the query.
pub(crate) const U32: i32 = -1;
pub(crate) const F32: i32 = -2;
pub(crate) const BOOL: i32 = -3;
pub(crate) const S32: i32 = -4;
pub(crate) const VECTOR: i32 = -5;
pub(crate) const MATRIX: i32 = -6;
pub(crate) const POINTER: i32 = -7;
pub(crate) const ACCEL_TYPE: i32 = -8;
pub(crate) const INT: i32 = -9;
pub(crate) const UINT: i32 = -10;
pub(crate) const LOCAL: i32 = -11;
pub(crate) const QUERY: i32 = -12;
pub(crate) const SCENE: i32 = -13;
pub(crate) const SOURCE: i32 = -14;
pub(crate) const LABEL: i32 = -15;
pub(crate) const ADD_LABEL: i32 = -16;
pub(crate) const SELECTION: i32 = -17;
pub(crate) const LOOP: i32 = -18;
pub(crate) const EXTRACT: i32 = -19;
pub(crate) const ELEMENT: i32 = -20;
pub(crate) const STRUCTURE: i32 = -21;
pub(crate) const C0: i32 = -22;
const LOAD: i32 = 61;
const STORE: i32 = 62;
const ACCESS: i32 = 65;
const CONSTRUCT: i32 = 80;
const CAST: i32 = 124;
const ADD: i32 = 128;
const LOGICAL_AND: i32 = 167;
const SELECT: i32 = 169;
const EQ: i32 = 170;
const NE: i32 = 171;
const LT: i32 = 176;
const FLOAT_LE: i32 = 188;
const SHR: i32 = 194;
const SHL: i32 = 196;
const OR: i32 = 197;
const AND: i32 = 199;
const BRANCH: i32 = 249;
pub(crate) const CONDITIONAL: i32 = 250;
pub(crate) const INIT: i32 = 4473;
const TERMINATE: i32 = 4474;
const CONFIRM: i32 = 4476;
pub(crate) const PROCEED: i32 = 4477;
const HIT_TYPE: i32 = 4479;
const DISTANCE: i32 = 6018;
const CUSTOM_ID: i32 = 6019;
const INSTANCE: i32 = 6020;
const GEOMETRY: i32 = 6022;
const PRIMITIVE: i32 = 6023;
const BARYCENTRICS: i32 = 6024;
const FRONT: i32 = 6025;
const FORWARD: i32 = 6031;
const INVERSE: i32 = 6032;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) opcode: i32,
    pub(crate) args: [i32; 7],
}

const _: () = assert!(size_of::<Step>() == 32);

struct Builder<'a> {
    rows: &'a [Cell<MaybeUninit<Step>>],
    count: Cell<usize>,
    hit_storage: Cell<Option<[i32; 3]>>,
}

impl Builder<'_> {
    // Preserve expression evaluation order so IDs, literals and SPIR-V bytes
    // match the typed wrappers. Slot zero is always null.
    fn emit<const N: usize>(&self, opcode: i32, args: [i32; N]) -> i32 {
        let index = self.count.get();
        if let Some(row) = self.rows.get(index) {
            let mut step = Step {
                opcode,
                args: [0; 7],
            };
            step.args[..N].copy_from_slice(&args);
            row.set(MaybeUninit::new(step));
        }
        self.count.set(index + 1);
        (index + 1) as i32
    }

    fn label(&self) -> i32 {
        self.emit(LABEL, [])
    }

    fn mark(&self, label: i32) {
        self.emit(ADD_LABEL, [label]);
    }

    fn jump(&self, label: i32) {
        self.emit(BRANCH, [0, label]);
    }

    fn select(&self, condition: i32, yes: i32, no: i32, merge: i32) {
        self.emit(SELECTION, [merge]);
        self.emit(CONDITIONAL, [0, condition, yes, no]);
    }

    fn init(&self, float: i32, first: i32) {
        let src = |offset, ty| self.emit(SOURCE, [first + offset, ty]);
        let vector = |i| {
            let v = self.emit(VECTOR, [float, 3]);
            self.emit(CONSTRUCT, [v, src(i, 3), src(i + 1, 3), src(i + 2, 3)])
        };
        let accel = self.emit(LOAD, [self.emit(ACCEL_TYPE, []), self.emit(SCENE, [])]);
        // AggregateType.U32 = 6, AggregateType.FP32 = 3.
        self.emit(
            INIT,
            [
                accel,
                src(0, 6),
                src(1, 6),
                vector(2),
                src(5, 3),
                vector(6),
                src(9, 3),
            ],
        );
    }

    fn store(&self, uint: i32, index: i32, value: i32) {
        // These declarations are interned by the SPIR-V writer. Keep the
        // first handles to avoid re-allocating and hashing them on each store.
        let [ty, memory, signed] = self.hit_storage.get().unwrap_or_else(|| {
            let handles = [
                self.emit(POINTER, [uint, 0]),
                self.emit(LOCAL, []),
                self.emit(S32, []),
            ];
            self.hit_storage.set(Some(handles));
            handles
        });
        let offset = self.emit(INT, [signed, index]);
        self.emit(STORE, [0, self.emit(ACCESS, [ty, memory, offset]), value]);
    }

    fn proceed(&self) {
        let uint = self.emit(U32, []);
        let boolean = self.emit(BOOL, []);
        let active = self.emit(PROCEED, [boolean, self.emit(QUERY, [])]);
        let value = self.emit(
            SELECT,
            [
                uint,
                active,
                self.emit(INT, [uint, 1]),
                self.emit(INT, [uint, 0]),
            ],
        );
        self.store(uint, 21, value);
    }

    fn intersection(&self, trace: bool, scope: i32, words: i32) {
        let uint = self.emit(U32, []);
        let float = self.emit(F32, []);
        let boolean = self.emit(BOOL, []);
        let query = self.emit(QUERY, []);
        let zero = self.emit(INT, [uint, 0]);
        let one = self.emit(INT, [uint, 1]);
        let two = if trace { 0 } else { self.emit(INT, [uint, 2]) };
        let target = self.emit(INT, [self.emit(S32, []), scope]);
        let store = |i, value| self.store(uint, i, value);
        let bits = |value| self.emit(CAST, [uint, value]);
        let get = |op, ty| self.emit(op, [ty, query, target]);

        if trace {
            for i in 0..22 {
                store(i, zero);
            }
            self.init(float, 1);
            let [header, candidate, next, done] = std::array::from_fn(|_| self.label());
            self.jump(header);
            self.mark(header);
            let active = self.emit(PROCEED, [boolean, query]);
            self.emit(LOOP, [done, next]);
            self.emit(CONDITIONAL, [0, active, candidate, done]);
            self.mark(candidate);
            store(21, one); // Unexpected procedural/nonopaque candidate.
            self.jump(next);
            self.mark(next);
            self.jump(header);
            self.mark(done);
        }

        let raw = get(HIT_TYPE, uint);
        // A candidate triangle has type zero. Normalize it to committed
        // type one, leaving all other candidates distinguishable as two.
        let triangle = if trace {
            store(0, raw);
            0
        } else {
            let triangle = self.emit(EQ, [boolean, raw, if scope == 1 { one } else { zero }]);
            store(
                0,
                if scope == 1 {
                    raw
                } else {
                    self.emit(SELECT, [uint, triangle, one, two])
                },
            );
            triangle
        };
        let hit = self.label();
        let merge = self.label();
        let triangle = if trace {
            self.emit(EQ, [boolean, raw, one])
        } else {
            triangle
        };
        self.select(triangle, hit, merge, merge);
        self.mark(hit);
        store(1, bits(get(DISTANCE, float)));
        for (i, op) in [PRIMITIVE, GEOMETRY, INSTANCE, CUSTOM_ID]
            .into_iter()
            .enumerate()
        {
            store(2 + i as i32, get(op, uint));
        }
        store(6, self.emit(SELECT, [uint, get(FRONT, boolean), one, zero]));
        let bary = get(BARYCENTRICS, self.emit(VECTOR, [float, 2]));
        for i in 0..2 {
            store(7 + i, bits(self.emit(EXTRACT, [float, bary, i])));
        }
        if scope == 1 {
            for (op, base) in [(INVERSE, 9), (FORWARD, 22)] {
                if op == FORWARD && (trace || words < 34) {
                    break;
                }
                let matrix = self.emit(MATRIX, [self.emit(VECTOR, [float, 3]), 4]);
                let transform = get(op, matrix);
                for row in 0..3 {
                    for col in 0..4 {
                        let value = self.emit(ELEMENT, [float, transform, col, row]);
                        store(base + 4 * row + col, bits(value));
                    }
                }
            }
        }
        self.jump(merge);
        self.mark(merge);
    }
}

// Private state ABI from InstEmitAmpereTtu.cs.
const FLAGS: i32 = 0;
const ORIGIN: i32 = 4;
const DIRECTION: i32 = 8;
const TRI_STATE: i32 = 13;
const ROOT: i32 = 16;
const HAS_INIT: i32 = 22;
const PREVIOUS: i32 = 24;
const PREVIOUS_T: i32 = 25;
const OUT_300: i32 = 26;
const OUT_320: i32 = 30;
const OUT_380: i32 = 32;

struct Ttu<'a> {
    b: &'a Builder<'a>,
    uint: i32,
    signed: i32,
    float: i32,
    boolean: i32,
    vec2: i32,
    vec3: i32,
    private: i32,
    uniform: i32,
    accel: i32,
    query: i32,
    memory: i32,
    zero: i32,
    one: i32,
    sign: i32,
    abs: i32,
    candidate: i32,
    committed: i32,
    offsets: [Cell<i32>; 160],
}

impl<'a> Ttu<'a> {
    fn new(b: &'a Builder<'a>) -> Self {
        let uint = b.emit(U32, []);
        let signed = b.emit(S32, []);
        let float = b.emit(F32, []);
        let boolean = b.emit(BOOL, []);
        Self {
            b,
            uint,
            signed,
            float,
            boolean,
            vec2: b.emit(VECTOR, [float, 2]),
            vec3: b.emit(VECTOR, [float, 3]),
            private: b.emit(POINTER, [uint, 0]),
            uniform: b.emit(POINTER, [float, 1]),
            accel: b.emit(ACCEL_TYPE, []),
            query: b.emit(QUERY, []),
            memory: b.emit(LOCAL, []),
            zero: b.emit(UINT, [uint, 0]),
            one: b.emit(UINT, [uint, 1]),
            sign: b.emit(UINT, [uint, i32::MIN]),
            abs: b.emit(UINT, [uint, i32::MAX]),
            candidate: b.emit(INT, [signed, 0]),
            committed: b.emit(INT, [signed, 1]),
            offsets: [const { Cell::new(0) }; 160],
        }
    }

    fn u(&self, value: u32) -> i32 {
        match value {
            0 => self.zero,
            1 => self.one,
            _ => self.b.emit(UINT, [self.uint, value as i32]),
        }
    }
    fn s(&self, value: i32) -> i32 {
        // State indices and the 32 TLAS address pairs span vector indices
        // 0..159. Only cache constants, never pointers across basic blocks.
        match value {
            0 => self.candidate,
            1 => self.committed,
            _ => {
                let Some(slot) = self.offsets.get(value as usize) else {
                    return self.b.emit(INT, [self.signed, value]);
                };
                if slot.get() == 0 {
                    slot.set(self.b.emit(INT, [self.signed, value]));
                }
                slot.get()
            }
        }
    }
    fn ptr(&self, index: i32) -> i32 {
        self.b
            .emit(ACCESS, [self.private, self.memory, self.s(index)])
    }
    fn load(&self, index: i32) -> i32 {
        self.b.emit(LOAD, [self.uint, self.ptr(index)])
    }
    fn load_float(&self, index: i32) -> i32 {
        self.b.emit(CAST, [self.float, self.load(index)])
    }
    fn store(&self, index: i32, value: i32) {
        self.b.emit(STORE, [0, self.ptr(index), value]);
    }
    fn bits(&self, value: i32) -> i32 {
        self.b.emit(CAST, [self.uint, value])
    }
    fn bin(&self, op: i32, a: i32, b: i32) -> i32 {
        self.b.emit(op, [self.uint, a, b])
    }
    fn test(&self, op: i32, a: i32, b: i32) -> i32 {
        self.b.emit(op, [self.boolean, a, b])
    }
    fn choose(&self, condition: i32, a: i32, b: i32) -> i32 {
        self.b.emit(SELECT, [self.uint, condition, a, b])
    }
    fn pack(&self, geom: i32, prim: i32) -> i32 {
        // Mode 5 is the fallback. Prefer each successively smaller mode
        // when both indices fit its division of the 28 payload bits.
        let mut result = self.bin(
            OR,
            self.u(5 << 29),
            self.bin(
                OR,
                self.bin(SHL, self.bin(AND, geom, self.u(0xfffff)), self.u(8)),
                self.bin(AND, prim, self.u(0xff)),
            ),
        );
        let mut packed = [0; 5];
        let mut fits = [0; 5];
        for mode in (1..=4).rev() {
            let shift = 28 - mode as u32 * 4;
            packed[mode] = self.bin(
                OR,
                self.u((mode as u32) << 29),
                self.bin(OR, self.bin(SHL, geom, self.u(shift)), prim),
            );
        }
        packed[0] = self.bin(AND, prim, self.u(0x0fff_ffff));
        for mode in (0..=4).rev() {
            let width = mode as u32 * 4;
            let geometry_fits = if mode == 0 {
                self.test(EQ, geom, self.zero)
            } else {
                self.test(LT, geom, self.u(1 << width))
            };
            fits[mode] = self.test(
                LOGICAL_AND,
                geometry_fits,
                self.test(LT, prim, self.u(1 << (28 - width))),
            );
        }
        for mode in (0..=4).rev() {
            result = self.choose(fits[mode], packed[mode], result);
        }
        result
    }
    fn miss(&self) {
        for i in OUT_300..OUT_380 + 4 {
            self.store(
                i,
                if i == OUT_300 + 3 {
                    self.u(0xe000_0000)
                } else {
                    self.zero
                },
            );
        }
        self.store(PREVIOUS, self.zero);
    }
    fn hit(&self, candidate: bool) {
        let scope = if candidate {
            self.candidate
        } else {
            self.committed
        };
        let get = |op, ty| self.b.emit(op, [ty, self.query, scope]);
        let distance = self.bits(get(DISTANCE, self.float));
        let geom = get(GEOMETRY, self.uint);
        let prim = get(PRIMITIVE, self.uint);
        let instance = get(INSTANCE, self.uint);
        let front = get(FRONT, self.boolean);
        let bary = get(BARYCENTRICS, self.vec2);
        let coord = |i| {
            self.bin(
                AND,
                self.bits(self.b.emit(EXTRACT, [self.float, bary, i])),
                self.abs,
            )
        };
        let u = coord(0);
        let v = coord(1);
        let back = self.choose(front, self.zero, self.sign);
        let distance_word = if candidate {
            self.bin(OR, distance, self.sign)
        } else {
            self.bin(AND, distance, self.abs)
        };
        self.store(OUT_300, self.pack(geom, prim));
        self.store(OUT_300 + 1, distance_word);
        self.store(OUT_300 + 2, self.bin(OR, u, back));
        self.store(OUT_300 + 3, v);
        self.store(OUT_320, self.zero);
        self.store(OUT_320 + 1, self.bin(ADD, instance, self.one));
        self.store(OUT_380, self.zero);
        self.store(OUT_380 + 1, if candidate { self.one } else { self.zero });
        self.store(OUT_380 + 2, self.zero);
        self.store(OUT_380 + 3, self.zero);
        self.store(PREVIOUS, if candidate { self.one } else { self.zero });
        if candidate {
            self.store(PREVIOUS_T, self.bin(AND, distance, self.abs));
        }
    }

    fn initialize(&self, state: i32, slots: &[i32]) -> bool {
        let b = self.b;
        let flags = self.load(FLAGS);
        let mask = self.bin(AND, self.bin(SHR, flags, self.u(24)), self.u(255));
        let first = self.bin(SHR, self.bin(AND, flags, self.u(128)), self.u(5));
        let face = self.bin(AND, flags, self.u(48));
        let action = |offset| self.bin(AND, self.bin(SHR, state, self.u(offset)), self.u(3));
        let opaque = action(12);
        let other = action(16);
        let both = |value| {
            self.test(
                LOGICAL_AND,
                self.test(EQ, opaque, value),
                self.test(EQ, other, value),
            )
        };
        let force = self.choose(both(self.zero), self.u(1), self.zero);
        let transparent = self.choose(both(self.one), self.u(2), self.zero);
        let cull = self.choose(self.test(EQ, opaque, self.u(2)), self.u(64), self.zero);
        let cull_other = self.choose(self.test(EQ, other, self.u(2)), self.u(128), self.zero);
        let flags = self.bin(
            OR,
            self.bin(OR, first, face),
            self.bin(
                OR,
                self.bin(OR, force, transparent),
                self.bin(OR, cull, cull_other),
            ),
        );
        let vector = |i| {
            b.emit(
                CONSTRUCT,
                [
                    self.vec3,
                    self.load_float(i),
                    self.load_float(i + 1),
                    self.load_float(i + 2),
                ],
            )
        };
        let origin = vector(ORIGIN);
        let near = self.load_float(ORIGIN + 3);
        let direction = vector(DIRECTION);
        let far = self.load_float(DIRECTION + 3);
        self.store(PREVIOUS, self.zero);
        let init = |slot| {
            let accel = b.emit(LOAD, [self.accel, b.emit(STRUCTURE, [slot])]);
            b.emit(INIT, [accel, flags, mask, origin, near, direction, far]);
        };
        let Some((&last, checked)) = slots.split_last() else {
            return false;
        };
        if checked.is_empty() {
            init(last);
            return true;
        }
        // Compare the TLAS root with each c[0] pair in dictionary order.
        // The last binding is the default. Close the nested selections in
        // reverse order, without recursion.
        // The stage ABI exposes 32 slots. No extra allocation on that path.
        let mut inline = [0; 32];
        let mut overflow = Vec::new();
        let merges = if checked.len() <= inline.len() {
            &mut inline[..checked.len()]
        } else {
            if overflow.try_reserve_exact(checked.len()).is_err() {
                return false;
            }
            overflow.resize(checked.len(), 0);
            overflow.as_mut_slice()
        };
        let buffer = b.emit(C0, []);
        let lo = self.load(ROOT);
        let high_mask = self.u(0x0fff_ffff);
        let hi = self.bin(AND, self.load(ROOT + 1), high_mask);
        let read = |word| {
            let addr = b.emit(
                ACCESS,
                [
                    self.uniform,
                    buffer,
                    self.s(0),
                    self.s(word / 4),
                    self.s(word & 3),
                ],
            );
            self.bits(b.emit(LOAD, [self.float, addr]))
        };
        for (&slot, saved) in checked.iter().zip(merges.iter_mut()) {
            let word = slot.wrapping_mul(2).wrapping_add(0x900 / 4);
            let low = read(word);
            let high = self.bin(AND, read(word.wrapping_add(1)), high_mask);
            let same = self.test(LOGICAL_AND, self.test(EQ, lo, low), self.test(EQ, hi, high));
            let [found, next, merge] = std::array::from_fn(|_| b.label());
            b.select(same, found, next, merge);
            b.mark(found);
            init(slot);
            b.jump(merge);
            b.mark(next);
            *saved = merge;
        }
        init(last);
        for &merge in merges.iter().rev() {
            b.jump(merge);
            b.mark(merge);
        }
        true
    }

    fn step(&self, slots: &[i32]) -> bool {
        let b = self.b;
        let state = self.load(TRI_STATE);
        let degenerate = self.test(EQ, self.bin(AND, state, self.u(3)), self.u(3));
        let [skip, run, done] = std::array::from_fn(|_| b.label());
        b.select(degenerate, skip, run, done);
        b.mark(skip);
        self.miss();
        b.jump(done);
        b.mark(run);
        let start = self.test(NE, self.load(HAS_INIT), self.zero);
        let [init, resume, advance] = std::array::from_fn(|_| b.label());
        b.select(start, init, resume, advance);
        b.mark(init);
        if !self.initialize(state, slots) {
            return false;
        }
        b.jump(advance);

        // Confirm a suspended candidate only when the new upper bound
        // has shrunk to or below its previous distance.
        b.mark(resume);
        let paused = self.test(NE, self.load(PREVIOUS), self.zero);
        let shrunk = self.test(
            FLOAT_LE,
            self.load_float(DIRECTION + 3),
            self.load_float(PREVIOUS_T),
        );
        let accept = self.test(LOGICAL_AND, paused, shrunk);
        let [confirm, after] = std::array::from_fn(|_| b.label());
        b.select(accept, confirm, after, after);
        b.mark(confirm);
        b.emit(CONFIRM, [0, self.query]);
        b.jump(after);
        b.mark(after);
        b.jump(advance);

        // Procedural AABBs proceed to the next candidate. A triangle
        // pauses the query. An exhausted query returns a hit or a miss.
        b.mark(advance);
        let [
            header,
            candidate,
            triangle,
            other,
            complete,
            hit,
            miss,
            merge,
            next,
            exit,
        ] = std::array::from_fn(|_| b.label());
        b.jump(header);
        b.mark(header);
        b.emit(LOOP, [exit, next]);
        let active = b.emit(PROCEED, [self.boolean, self.query]);
        b.emit(CONDITIONAL, [0, active, candidate, complete]);
        b.mark(candidate);
        let kind = b.emit(HIT_TYPE, [self.uint, self.query, self.candidate]);
        b.select(self.test(EQ, kind, self.zero), triangle, other, other);
        b.mark(triangle);
        self.hit(true);
        b.jump(exit);
        b.mark(other);
        b.jump(next);
        b.mark(complete);
        let kind = b.emit(HIT_TYPE, [self.uint, self.query, self.committed]);
        b.select(self.test(EQ, kind, self.one), hit, miss, merge);
        b.mark(hit);
        self.hit(false);
        b.jump(merge);
        b.mark(miss);
        self.miss();
        b.jump(merge);
        b.mark(merge);
        b.jump(exit);
        b.mark(next);
        b.jump(header);
        b.mark(exit);
        b.jump(done);
        b.mark(done);
        true
    }
}

// Flags indicate the scene, query and constant source 1. The bridge
// reports zero words for absent or incorrectly typed memory declarations.
fn lower(
    builder: &Builder<'_>,
    op: i32,
    sources: i32,
    words: i32,
    operand: i32,
    flags: i32,
    slots: &[i32],
) -> i32 {
    let scene = flags & 1 != 0;
    let query = flags & 2 != 0;
    let constant = flags & 4 != 0;
    match op {
        0 if sources == 11 && scene && constant && operand == 1 && words >= 22 => {
            builder.intersection(true, 1, words);
        }
        1 if sources == 10 && scene => builder.init(builder.emit(F32, []), 0),
        2 if sources == 1 && words >= 22 => builder.proceed(),
        3 if sources == 2 && words >= 22 && constant && matches!(operand, 0 | 1) => {
            builder.intersection(false, operand, words);
        }
        4 | 5 => {
            builder.emit(
                if op == 4 { CONFIRM } else { TERMINATE },
                [0, builder.emit(QUERY, [])],
            );
        }
        6 if sources == 2 && words >= 48 && constant => {
            if slots.is_empty() || !query {
                return -8;
            }
            if !Ttu::new(builder).step(slots) {
                return -9;
            }
        }
        0..=6 => return -1 - op,
        _ => return -9,
    }
    let count = builder.count.get();
    if count > builder.rows.len() {
        -9
    } else {
        count as i32
    }
}

/// Reuse per-shader scratch space. The longest sequence is a TTU step
/// with one comparison and nested selection for each non-default TLAS.
pub(crate) fn plan(
    op: i32,
    sources: i32,
    words: i32,
    operand: i32,
    flags: i32,
    slots: &[i32],
    steps: &mut Vec<Step>,
) -> Result<(), i32> {
    steps.clear();
    let capacity = match op {
        4 | 5 => 2,
        1 | 2 => 32,
        6 if slots.len() <= 32 => 512 + 32 * slots.len(),
        6 => return Err(-9),
        _ => 512,
    };
    steps.reserve(capacity);
    let builder = Builder {
        rows: Cell::from_mut(steps.spare_capacity_mut()).as_slice_of_cells(),
        count: Cell::new(0),
        hit_storage: Cell::new(None),
    };
    let count = lower(&builder, op, sources, words, operand, flags, slots);
    if count <= 0 {
        return Err(count);
    }
    // SAFETY: emit initializes every row up to capacity in sequence. lower
    // returns a positive count only if the entire plan fits the allocation.
    unsafe { steps.set_len(count as usize) };
    Ok(())
}

// SAFETY: the managed adapter lends disjoint, aligned arrays of slots and
// output records for this synchronous call. No managed pointer is retained.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_spv_ray(
    op: i32,
    sources: i32,
    words: i32,
    operand: i32,
    flags: i32,
    input: *const i32,
    len: i32,
    output: *mut Step,
    capacity: i32,
) -> i32 {
    if !(0..=(i32::MAX - 512) / 32).contains(&len)
        || (len != 0 && (input.is_null() || !input.is_aligned()))
        || output.is_null()
        || !output.is_aligned()
        || capacity <= 0
    {
        return -9;
    }
    let slots = if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(input, len as usize) }
    };
    // Rented storage need not be initialized. Only completed rows are read.
    let rows =
        unsafe { slice::from_raw_parts_mut(output.cast::<MaybeUninit<Step>>(), capacity as usize) };
    let builder = Builder {
        rows: Cell::from_mut(rows).as_slice_of_cells(),
        count: Cell::new(0),
        hit_storage: Cell::new(None),
    };
    lower(&builder, op, sources, words, operand, flags, slots)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emit(
        kind: i32,
        words: i32,
        operand: i32,
        flags: i32,
        slots: &[i32],
        out: &mut [Step],
    ) -> i32 {
        // SAFETY: two disjoint, sized buffers borrowed for one call.
        unsafe {
            feo_ryu_spv_ray(
                kind,
                [11, 10, 1, 2, 0, 0, 2][kind as usize],
                words,
                operand,
                flags,
                slots.as_ptr(),
                slots.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        }
    }

    #[test]
    fn bounded_rows_and_balanced_labels() {
        let mut rows = vec![Step::default(); 512 + 32 * 64];
        let mut direct = Vec::new();
        for seed in 0i32..256 {
            let slots: Vec<_> = (0..=seed % 64)
                .map(|i| seed.wrapping_mul(0x4321_0021).wrapping_add(i))
                .collect();
            for kind in 0..=6 {
                let words = if kind == 6 { 48 } else { 22 + (seed / 2) % 24 };
                let operand = if kind == 0 { 1 } else { seed % 2 };
                let cap = match kind {
                    4 | 5 => 2,
                    1 | 2 => 32,
                    6 => 512 + 32 * slots.len(),
                    _ => 512,
                };
                let n = emit(kind, words, operand, 7, &slots, &mut rows[..cap]);
                assert!(n > 0);
                let result = plan(
                    kind,
                    [11, 10, 1, 2, 0, 0, 2][kind as usize],
                    words,
                    operand,
                    7,
                    &slots,
                    &mut direct,
                );
                let plan = &rows[..n as usize];
                if kind == 6 && slots.len() > 32 {
                    assert_eq!(result, Err(-9));
                    assert!(direct.is_empty());
                } else {
                    result.unwrap();
                    assert_eq!(direct, plan);
                }
                let labels = plan.iter().filter(|s| s.opcode == LABEL).count();
                assert_eq!(
                    labels,
                    plan.iter().filter(|s| s.opcode == ADD_LABEL).count()
                );
                assert_eq!(
                    plan.iter().filter(|s| s.opcode == INIT).count(),
                    match kind {
                        0 | 1 => 1,
                        6 => slots.len(),
                        _ => 0,
                    }
                );
                if kind == 6 {
                    let bindings = plan
                        .iter()
                        .filter(|s| s.opcode == STRUCTURE)
                        .map(|s| s.args[0]);
                    assert!(bindings.eq(slots.iter().copied()));
                }
                assert_eq!(
                    emit(kind, words, operand, 7, &slots, &mut rows[..n as usize - 1]),
                    -9
                );
            }
        }
    }

    #[test]
    fn hit_records_keep_the_fault_word_and_matrix_order() {
        let mut rows = [Step::default(); 512];
        for (kind, scope, words, transforms) in [
            (0, 1, 34, 1),
            (3, 0, 34, 0),
            (3, 1, 22, 1),
            (3, 1, 33, 1),
            (3, 1, 34, 2),
        ] {
            let n = emit(kind, words, scope, 7, &[], &mut rows);
            let plan = &rows[..n as usize];
            let at = |id: i32| plan[id as usize - 1];
            let mut stores = plan.iter().filter(|s| s.opcode == STORE).map(|s| {
                let pointer = at(s.args[1]);
                assert_eq!(pointer.opcode, ACCESS);
                let index = at(pointer.args[2]);
                assert_eq!(index.opcode, INT);
                index.args[1]
            });
            if kind == 0 {
                assert!(stores.by_ref().take(22).eq(0..22));
                assert_eq!(stores.next(), Some(21));
            }
            let mut expected: Vec<_> = (0..9).collect();
            let mut coords = plan.iter().filter(|s| s.opcode == ELEMENT);
            for (op, base) in [(INVERSE, 9), (FORWARD, 22)].into_iter().take(transforms) {
                for row in 0..3 {
                    for col in 0..4 {
                        let element = coords.next().unwrap();
                        assert_eq!(at(element.args[1]).opcode, op);
                        assert_eq!(&element.args[2..4], &[col, row]);
                        expected.push(base + row * 4 + col);
                    }
                }
            }
            assert!(coords.next().is_none());
            assert!(stores.eq(expected));
        }
    }

    #[test]
    fn rejects_invalid_context_before_emission() {
        let mut rows = [Step::default(); 512];
        assert_eq!(emit(0, 22, 1, 6, &[], &mut rows), -1);
        assert_eq!(emit(1, 22, 0, 6, &[], &mut rows), -2);
        assert_eq!(emit(2, 21, 0, 7, &[], &mut rows), -3);
        assert_eq!(emit(3, 22, 2, 7, &[], &mut rows), -4);
        assert_eq!(emit(6, 47, 0, 7, &[], &mut rows), -7);
        assert_eq!(emit(6, 48, 0, 7, &[], &mut rows), -8);
        assert_eq!(emit(6, 48, 0, 5, &[0], &mut rows), -8);
        assert!(rows.iter().all(|s| s.opcode == 0));
    }
}
