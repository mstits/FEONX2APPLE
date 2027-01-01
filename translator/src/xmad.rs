// SPDX-License-Identifier: MIT
//! Fuse Maxwell XMAD sequences, adapted from Ryujinx.Graphics.Shader
//! Translation/Optimizations/XmadOptimizer.cs.
//! Copyright (c) Ryujinx Team and Contributors.

// The bridge passes exact integer opcodes from the pinned Instruction.cs.
// Constants and opaque values are distinct leaves. All comparisons except
// the two immediate factors of 32x16 use operand identity, not value.
const IMMEDIATE: i32 = -1;
const LEAF: i32 = 0;
const ADD: i32 = 2;
const AND: i32 = 20;
const OR: i32 = 23;
const COPY: i32 = 53;
const MUL: i32 = 95;
const SHL: i32 = 104;
const SHR: i32 = 106;
const NONE: i32 = -1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Def {
    pub(crate) inst: i32,
    pub(crate) a: i32,
    pub(crate) b: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edit {
    pub(crate) dest: i32,
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) addend: i32,
}

#[derive(PartialEq)]
enum Miss {
    Skip,
    // The pinned pass dereferences three unchecked mask/shift results.
    // Stop here so the managed walker commits only the preceding edits.
    Null,
}

type Match<T> = Result<T, Miss>;

struct Graph<'a>(&'a [Def]);

impl Graph<'_> {
    fn pair(&self, id: i32, inst: i32) -> Match<(i32, i32)> {
        let d = self.0[id as usize];
        (d.inst == inst).then_some((d.a, d.b)).ok_or(Miss::Skip)
    }

    fn constant(&self, id: i32) -> Option<i32> {
        let d = self.0[id as usize];
        (d.inst == IMMEDIATE).then_some(d.a)
    }

    fn source(&self, id: i32, inst: i32, amount: i32) -> Match<i32> {
        let (src, arg) = self.pair(id, inst)?;
        (self.constant(arg) == Some(amount))
            .then_some(src)
            .ok_or(Miss::Skip)
    }

    fn low(&self, id: i32) -> Match<i32> {
        self.source(id, AND, 0xffff)
    }

    fn uncopy(&self, mut id: i32) -> Match<i32> {
        // Phi nodes are leaves. Bound the walk even on cyclic input.
        for _ in 0..self.0.len() {
            let d = self.0[id as usize];
            if d.inst != COPY && !(d.inst == ADD && self.constant(d.b) == Some(0)) {
                return Ok(id);
            }
            id = d.a;
        }
        Err(Miss::Skip)
    }

    fn low_product(&self, id: i32) -> Match<(i32, i32, i32)> {
        let id = self.uncopy(id)?;
        let (product, addend) = self.pair(id, ADD).unwrap_or((id, NONE));
        let (a, b) = self.pair(product, MUL)?;
        Ok((self.low(a)?, self.low(b)?, addend))
    }

    fn high_factor(&self, lhs: i32, x: i32) -> Match<i32> {
        let (a, b) = self.pair(self.source(lhs, SHL, 16)?, MUL)?;
        (self.source(a, SHR, 16)? == x)
            .then_some(b)
            .ok_or(Miss::Skip)
    }

    fn full(&self, root: Edit) -> Match<Edit> {
        let (lo, shifted) = self.pair(root.y, ADD)?;
        let (x, y, addend) = self.low_product(lo)?;
        // The merged word carries both x.low * y.high and y.low.
        let merged = self.uncopy(self.source(shifted, SHL, 16).map_err(|_| Miss::Null)?)?;
        let (product, packed) = self.pair(merged, OR)?;
        let (a, b) = self.pair(self.uncopy(self.low(product)?)?, MUL)?;
        if self.low(a)? != x || self.source(b, SHR, 16)? != y || self.source(packed, SHL, 16)? != y
        {
            return Err(Miss::Skip);
        }
        let factor = self.high_factor(root.x, x)?;
        if self.uncopy(self.source(factor, SHR, 16).map_err(|_| Miss::Null)?)? != merged {
            return Err(Miss::Skip);
        }
        Ok(Edit {
            x,
            y,
            addend,
            ..root
        })
    }

    fn half(&self, root: Edit) -> Match<Edit> {
        let (x, y, addend) = self.low_product(root.y)?;
        let factor = self.high_factor(root.x, x)?;
        let other = self.low(factor).map_err(|_| Miss::Null)?;
        let Some(value @ 0..=65535) = self.constant(y) else {
            return Err(Miss::Skip);
        };
        if self.constant(other) != Some(value) {
            return Err(Miss::Skip);
        }
        Ok(Edit {
            x,
            y,
            addend,
            ..root
        })
    }
}

pub(crate) fn plan(rows: &mut [Def], roots: &mut [Edit]) -> i32 {
    let count = rows.len() - roots.len();
    let valid = |id: i32| (id as usize) < count;
    if rows[..count].iter().any(|d| match d.inst {
        IMMEDIATE | LEAF => false,
        COPY => !valid(d.a),
        ADD | AND | OR | MUL | SHL | SHR => !valid(d.a) || !valid(d.b),
        _ => true,
    }) || roots
        .iter()
        .any(|e| (e.dest != NONE && !valid(e.dest)) || !valid(e.x) || !valid(e.y))
    {
        return -1;
    }

    for (i, root) in roots.iter_mut().enumerate() {
        let graph = Graph(rows);
        let result = match graph.full(*root) {
            Err(Miss::Skip) => graph.half(*root),
            result => result,
        };
        match result {
            Err(Miss::Skip) => {
                root.x = NONE;
                continue;
            }
            Err(Miss::Null) => return i as i32,
            Ok(edit) => *root = edit,
        }
        // A later candidate may depend on this one. Model the exact
        // replacement, using one private temporary per multiply-add.
        if root.dest != NONE {
            let mul = Def {
                inst: MUL,
                a: root.x,
                b: root.y,
            };
            rows[root.dest as usize] = if root.addend == NONE {
                mul
            } else {
                rows[count + i] = mul;
                Def {
                    inst: ADD,
                    a: (count + i) as i32,
                    b: root.addend,
                }
            };
        }
    }
    roots.len() as i32
}

/// Plan all candidate integer adds in one block, in linked-list order.
/// Each root starts with (dest, lhs, rhs, unused). On return x = -1 means
/// keep the original, otherwise emit x * y (+ addend unless it is -1).
/// Returns -1 for bad input, or the number of candidates processed before
/// the end of the block or a null dereference in the pinned pass.
///
/// # Safety
/// The caller lends disjoint, initialized, aligned arrays of `length` rows
/// (including `count` trailing scratch rows) and `count` edits for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_xmad(
    rows: *mut Def,
    length: i32,
    roots: *mut Edit,
    count: i32,
) -> i32 {
    if rows.is_null() || roots.is_null() || count <= 0 || count >= length {
        return -1;
    }
    // SAFETY: The managed bridge pins both disjoint buffers for this call.
    unsafe {
        plan(
            std::slice::from_raw_parts_mut(rows, length as usize),
            std::slice::from_raw_parts_mut(roots, count as usize),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rows: &mut [Def], edits: &mut [Edit]) -> i32 {
        // SAFETY: Both arrays have the indicated lengths and are disjoint.
        unsafe {
            feo_ryu_xmad(
                rows.as_mut_ptr(),
                rows.len() as i32,
                edits.as_mut_ptr(),
                edits.len() as i32,
            )
        }
    }

    #[derive(Default)]
    struct Ir(Vec<Def>);

    impl Ir {
        fn put(&mut self, inst: i32, a: i32, b: i32) -> i32 {
            let id = self.0.len() as i32;
            self.0.push(Def { inst, a, b });
            id
        }

        fn copies(&mut self, mut id: i32, depth: i32) -> i32 {
            let zero = self.put(IMMEDIATE, 0, 0);
            for i in 0..depth {
                id = self.put(if i % 2 == 0 { COPY } else { ADD }, id, zero);
            }
            id
        }

        fn candidate(
            &mut self,
            seed: i32,
            x: i32,
            y: i32,
            addend: i32,
            prior: Option<i32>,
        ) -> Edit {
            let shift = self.put(IMMEDIATE, 16, 0);
            let mask = self.put(IMMEDIATE, 65535, 0);
            let xl = self.put(AND, x, mask);
            let yl = self.put(AND, y, mask);
            let xh = self.put(SHR, x, shift);
            let mut low = prior.unwrap_or_else(|| {
                let product = self.put(MUL, xl, yl);
                if addend == NONE {
                    product
                } else {
                    self.put(ADD, product, addend)
                }
            });
            low = self.copies(low, seed % 13);
            let (rhs, factor) = if seed & 1 == 0 {
                // Separate constants of identical value are valid here.
                let other = self.put(IMMEDIATE, self.0[y as usize].a, 0);
                let factor = self.put(AND, other, mask);
                (self.put(COPY, low, 0), factor)
            } else {
                let yh = self.put(SHR, y, shift);
                let cross = self.put(MUL, xl, yh);
                let cross = self.copies(cross, seed % 7);
                let cross = self.put(AND, cross, mask);
                let packed = self.put(SHL, y, shift);
                let merged = self.put(OR, cross, packed);
                let a = self.copies(merged, seed % 5);
                let b = self.copies(merged, seed % 11);
                let shifted = self.put(SHL, a, shift);
                (self.put(ADD, low, shifted), self.put(SHR, b, shift))
            };
            let upper = self.put(MUL, xh, factor);
            let lhs = self.put(SHL, upper, shift);
            let dest = self.put(ADD, lhs, rhs);
            Edit {
                dest,
                x: lhs,
                y: rhs,
                addend: 0,
            }
        }
    }

    #[test]
    fn both_widths_addends_copies_and_identity() {
        assert_eq!(size_of::<Def>(), 12);
        assert_eq!(size_of::<Edit>(), 16);
        for seed in 0..512 {
            let mut ir = Ir::default();
            let x = ir.put(LEAF, 0, 0);
            let value = [0, 65535, 65536, -1, seed * 97][seed as usize % 5];
            let y = ir.put(IMMEDIATE, value, 0);
            let z = ir.put(LEAF, 0, 0);
            let addend = if seed & 2 == 0 { NONE } else { z };
            let root = ir.candidate(seed, x, y, addend, None);
            let temp = ir.put(LEAF, 0, 0);
            let mut rows = ir.0.clone();
            let mut plan = [root];
            assert_eq!(run(&mut rows, &mut plan), 1);
            if seed % 2 == 0 && u16::try_from(value).is_err() {
                assert_eq!(plan[0].x, NONE);
                assert_eq!(rows, ir.0);
            } else {
                assert_eq!(
                    plan[0],
                    Edit {
                        x,
                        y,
                        addend,
                        ..root
                    }
                );
                let product = Def {
                    inst: MUL,
                    a: x,
                    b: y,
                };
                let expected = if addend == NONE {
                    product
                } else {
                    assert_eq!(rows[temp as usize], product);
                    Def {
                        inst: ADD,
                        a: temp,
                        b: z,
                    }
                };
                assert_eq!(rows[root.dest as usize], expected);
            }
            // Substituting an identical-looking x breaks the SSA identity test.
            ir.0.push(Def::default());
            let first_high = ir.0.iter_mut().find(|d| d.inst == SHR).unwrap();
            first_high.a = temp;
            let mut plan = [root];
            assert_eq!(run(&mut ir.0, &mut plan), 1);
            assert_eq!(plan[0].x, NONE);
        }
    }

    #[test]
    fn earlier_replacement_feeds_later_low_product() {
        for seed in [1, 3] {
            let mut ir = Ir::default();
            let x = ir.put(LEAF, 0, 0);
            let y = ir.put(LEAF, 0, 0);
            let z = ir.put(LEAF, 0, 0);
            let mask = ir.put(IMMEDIATE, 65535, 0);
            let a = ir.put(AND, x, mask);
            let b = ir.put(AND, y, mask);
            let addend = if seed == 1 { NONE } else { z };
            let first = ir.candidate(seed, a, b, addend, None);
            let second = ir.candidate(seed, x, y, NONE, Some(first.dest));
            let mut edits = [first, second];
            ir.0.extend([Def::default(); 2]);
            assert_eq!(run(&mut ir.0, &mut edits), 2);
            assert_eq!(
                edits[0],
                Edit {
                    x: a,
                    y: b,
                    addend,
                    ..first
                }
            );
            assert_eq!(
                edits[1],
                Edit {
                    x,
                    y,
                    addend,
                    ..second
                }
            );
        }
    }

    #[test]
    fn invalid_indices_cycles_and_partial_failure() {
        let mut ir = Ir::default();
        let x = ir.put(LEAF, 0, 0);
        let y = ir.put(IMMEDIATE, 77, 0);
        let first = ir.candidate(0, x, y, NONE, None);
        let second = ir.candidate(1, x, y, NONE, None);
        let mut edits = [first, second];
        ir.0.extend([Def::default(); 2]);
        let right = second.y as usize;
        ir.0[right].b = i32::MAX;
        assert_eq!(run(&mut ir.0, &mut edits), -1);
        assert_eq!(edits, [first, second]);
        ir.0[right].b = y; // missing the left shift of the merged value
        assert_eq!(run(&mut ir.0, &mut edits), 1);
        assert_eq!(edits[0].x, x);
        assert_eq!(edits[1], second);
        ir.0[right] = Def {
            inst: COPY,
            a: second.y,
            b: 0,
        };
        edits = [first, second];
        assert_eq!(run(&mut ir.0, &mut edits), 2);
        assert_eq!(edits[1].x, NONE);
        assert_eq!(run(&mut [], &mut edits), -1);
        assert_eq!(run(&mut ir.0, &mut []), -1);
        // SAFETY: Null pointers are rejected before constructing slices.
        assert_eq!(
            unsafe { feo_ryu_xmad(std::ptr::null_mut(), 2, edits.as_mut_ptr(), 1) },
            -1
        );
    }
}
