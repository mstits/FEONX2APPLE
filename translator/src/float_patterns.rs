// SPDX-License-Identifier: MIT
//! Deferred FMUL.RZ narrowing, adapted from Ryujinx.Graphics.Shader/
//! Translation/Optimizations/Optimizer.cs (Ryujinx Team and Contributors).
//!
//! Only fragment interpolation divides can keep hardware round-to-nearest.
//! Other live products must round consistently across shaders, including
//! trig prescaling with dead copies still present in the SSA use lists.

// Instruction.cs, IoVariable.cs and FmulRzFlags in Operation.cs are pinned.
const FP: i32 = 1 << 16;
const ABS: i32 = FP | 1;
const ADD: i32 = FP | 2;
const COPY: i32 = 53;
const DDX: i32 = 55;
const DDY: i32 = 56;
const DIV: i32 = FP | 58;
const MUL: i32 = FP | 95;
const NEG: i32 = FP | 98;
const FRAG_COORD: i32 = 9;
const RZ: i32 = 1;
const FTZ: i32 = 2;
const FMZ: i32 = 4;

// Synthetic leaves. An input with a different arity is still a possible
// attribute, but cannot be the specific fragment-coordinate component.
const CONSTANT: i32 = -1;
const INPUT: i32 = -2;
const OTHER_INPUT: i32 = -3;

#[derive(Default, Clone, Copy)]
#[repr(C)]
pub struct Def {
    pub(crate) inst: i32,
    pub(crate) a: i32,
    pub(crate) b: i32,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Site {
    pub(crate) dest: i32,
    pub(crate) flags: i32,
    pub(crate) live: i32,
}

pub(crate) struct Graph<'a>(pub(crate) &'a mut [Def]);

impl Graph<'_> {
    fn copy_source(&self, mut id: i32) -> i32 {
        for _ in 0..16 {
            let d = self.0[id as usize];
            if d.inst != COPY {
                break;
            }
            id = d.a;
        }
        id
    }

    fn unmodified(&self, id: i32) -> i32 {
        let mut id = self.copy_source(id);
        for inst in [NEG, ABS] {
            let d = self.0[id as usize];
            if d.inst == inst {
                id = self.copy_source(d.a);
            }
        }
        id
    }

    fn producer(&self, id: i32) -> Def {
        self.0[self.copy_source(id) as usize]
    }

    fn derivative_product(&self, id: i32, axis: i32, center: i32) -> bool {
        let mul = self.producer(id);
        if mul.inst != MUL {
            return false;
        }
        let deriv = self.producer(mul.a);
        deriv.inst == axis && self.copy_source(deriv.a) == center
    }

    // EmitIpa uses center + (ddx(center)*ox + ddy(center)*oy).
    // Both derivatives must refer to the very same SSA definition.
    fn offset(&self, id: i32) -> (Def, bool) {
        let add = self.producer(id);
        if add.inst == ADD {
            let center = self.copy_source(add.a);
            let delta = self.producer(add.b);
            if delta.inst == ADD
                && self.derivative_product(delta.a, DDX, center)
                && self.derivative_product(delta.b, DDY, center)
            {
                return (self.0[center as usize], true);
            }
        }
        (add, false)
    }

    fn constant(&self, id: i32, bits: i32) -> bool {
        let d = self.0[id as usize];
        d.inst == CONSTANT && d.a == bits
    }

    fn coord_w(&self, d: Def) -> bool {
        d.inst == INPUT && self.constant(d.a, FRAG_COORD) && self.constant(d.b, 3)
    }

    fn perspective(&self, attr: i32, rcp: i32) -> bool {
        let (mul, offset) = self.offset(self.unmodified(attr));
        if mul.inst != MUL {
            return false;
        }
        let a = self.producer(mul.a);
        let b = self.producer(mul.b);
        if !matches!(a.inst, INPUT | OTHER_INPUT)
            || !matches!(b.inst, INPUT | OTHER_INPUT)
            || !(self.coord_w(a) || self.coord_w(b))
        {
            return false;
        }

        let div = self.0[self.unmodified(rcp) as usize];
        if div.inst != DIV || !self.constant(self.copy_source(div.a), 0x3f80_0000) {
            return false;
        }
        let (w, w_offset) = self.offset(div.b);
        offset == w_offset && self.coord_w(w)
    }

    pub(crate) fn plan(&mut self, sites: &mut [Site]) -> bool {
        let valid = |id: i32| (id as usize) < self.0.len();
        if !self.0.iter().all(|d| match d.inst {
            INPUT | ADD | MUL | DIV => valid(d.a) && valid(d.b),
            NEG | ABS | COPY | DDX | DDY => valid(d.a),
            CONSTANT | OTHER_INPUT | 0 => true,
            _ => false,
        }) {
            return false;
        }
        for site in sites {
            if site.live == 0 {
                site.flags = 0;
                continue;
            }
            site.flags = RZ | (site.flags & (FTZ | FMZ));
            // Non-fragment shaders supply no producer graph.
            if site.dest == -1 {
                continue;
            }
            let Some(&mul) = self.0.get(site.dest as usize) else {
                return false;
            };
            if mul.inst != MUL {
                return false;
            }
            if self.perspective(mul.a, mul.b) || self.perspective(mul.b, mul.a) {
                site.flags &= FMZ;
            }
            // Both expansions replace the product by a copy of a select.
            // Neither can be a producer in any later IPA match.
            if site.flags != 0 {
                self.0[site.dest as usize] = Def::default();
            }
        }
        true
    }
}

/// Plan one shader function. The flags become an expansion mask.
///
/// # Safety
/// Nonempty buffers must be aligned, initialized, uniquely writable and
/// disjoint for the indicated element counts for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_narrow_fmul_rz(
    defs: *mut Def,
    length: i32,
    sites: *mut Site,
    count: i32,
) -> i32 {
    if length < 0 || count <= 0 || sites.is_null() || (length > 0 && defs.is_null()) {
        return -1;
    }
    // SAFETY: the bridge pins both spans and passes their element counts.
    let sites = unsafe { std::slice::from_raw_parts_mut(sites, count as usize) };
    let defs = if length == 0 {
        &mut []
    } else {
        // SAFETY: nonempty producer span, disjoint from the sites above.
        unsafe { std::slice::from_raw_parts_mut(defs, length as usize) }
    };
    if Graph(defs).plan(sites) { 0 } else { -1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(inst: i32, a: i32, b: i32) -> Def {
        Def { inst, a, b }
    }

    fn center() -> Vec<Def> {
        vec![
            def(CONSTANT, FRAG_COORD, 0),
            def(CONSTANT, 3, 0),
            def(INPUT, 0, 1),
            def(OTHER_INPUT, 0, 0),
            def(MUL, 2, 3),
            def(CONSTANT, 0x3f80_0000, 0),
            def(DIV, 5, 2),
            def(MUL, 4, 6),
        ]
    }

    fn append(defs: &mut Vec<Def>, inst: i32, a: i32, b: i32) -> i32 {
        let id = defs.len() as i32;
        defs.push(def(inst, a, b));
        id
    }

    fn offset(defs: &mut Vec<Def>, base: i32, y: i32) -> i32 {
        let dx = append(defs, DDX, base, 0);
        let dy = append(defs, DDY, y, 0);
        let x = append(defs, MUL, dx, 1);
        let y = append(defs, MUL, dy, 1);
        let delta = append(defs, ADD, x, y);
        append(defs, ADD, base, delta)
    }

    fn check(defs: &mut [Def], sites: &mut [Site]) -> i32 {
        // SAFETY: disjoint, exact-length test slices.
        unsafe {
            feo_ryu_narrow_fmul_rz(
                defs.as_mut_ptr(),
                defs.len() as i32,
                sites.as_mut_ptr(),
                sites.len() as i32,
            )
        }
    }

    #[test]
    fn interpolation_requires_matching_offsets_and_derivative_identity() {
        assert_eq!(size_of::<Def>(), 12);
        assert_eq!(size_of::<Site>(), 12);
        for variant in 0..512 {
            let mut defs = center();
            let mut attr = 4;
            if variant & 1 != 0 {
                let other = append(&mut defs, MUL, 2, 3);
                attr = offset(&mut defs, 4, if variant & 4 == 0 { 4 } else { other });
            }
            if variant & 2 != 0 {
                defs[6].b = offset(&mut defs, 2, 2);
            }
            if variant & 8 != 0 {
                attr = append(&mut defs, ABS, attr, 0);
                attr = append(&mut defs, NEG, attr, 0);
            }
            if variant & 16 != 0 {
                defs[5].a += 1;
            }
            defs[7] = if variant & 32 != 0 {
                def(MUL, 6, attr)
            } else {
                def(MUL, attr, 6)
            };
            let flags = RZ | ((variant >> 5) & (FTZ | FMZ));
            let live = variant & 256 == 0;
            let mut site = [Site {
                dest: 7,
                flags,
                live: i32::from(live),
            }];
            assert_eq!(check(&mut defs, &mut site), 0);
            let matches = variant & 16 == 0 && (variant & 3 == 0 || variant & 7 == 3);
            let expected = if !live {
                0
            } else if matches {
                flags & FMZ
            } else {
                flags
            };
            assert_eq!(site[0].flags, expected, "variant {variant}");
        }
    }

    #[test]
    fn earlier_expansion_invalidates_later_match() {
        let mut defs = center();
        let mut sites = [4, 7].map(|dest| Site {
            dest,
            flags: RZ | FTZ,
            live: 1,
        });
        assert_eq!(check(&mut defs, &mut sites), 0);
        assert_eq!(sites.map(|s| s.flags), [RZ | FTZ; 2]);
        sites[0].dest = -1;
        assert_eq!(check(&mut [], &mut sites[..1]), 0);
        assert_eq!(sites[0].flags, RZ | FTZ);
    }

    #[test]
    fn copy_limit_and_bad_edges() {
        for count in [16, 17] {
            let mut defs = center();
            for _ in 0..count {
                let num = defs[6].a;
                defs[6].a = append(&mut defs, COPY, num, 0);
            }
            let mut sites = [Site {
                dest: 7,
                flags: RZ,
                live: 1,
            }];
            assert_eq!(check(&mut defs, &mut sites), 0);
            assert_eq!(sites[0].flags, i32::from(count > 16));
            defs[6].a = -1;
            assert_eq!(check(&mut defs, &mut sites), -1);
        }
    }
    #[test]
    fn cycles_do_not_bypass_copy_limit() {
        let mut defs = center();
        defs[5] = def(COPY, 5, 0);
        let mut sites = [Site {
            dest: 7,
            flags: RZ | FMZ,
            live: 1,
        }];
        assert_eq!(check(&mut defs, &mut sites), 0);
        assert_eq!(sites[0].flags, RZ | FMZ);
    }

    #[test]
    fn absent_graph_and_invalid_lengths() {
        let mut site = Site {
            dest: -1,
            flags: RZ | FTZ | FMZ,
            live: 1,
        };
        let empty = std::ptr::null_mut();
        // SAFETY: the empty graph is never dereferenced. Invalid lengths and
        // missing buffers are rejected before construction of either slice.
        unsafe {
            assert_eq!(feo_ryu_narrow_fmul_rz(empty, 0, &mut site, 1), 0);
            assert_eq!(site.flags, RZ | FTZ | FMZ);
            assert_eq!(feo_ryu_narrow_fmul_rz(empty, -1, &mut site, 1), -1);
            assert_eq!(feo_ryu_narrow_fmul_rz(empty, 0, &mut site, 0), -1);
        }
    }
}
