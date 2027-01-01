// SPDX-License-Identifier: MIT
//! Shader prologue and return IR. Based on Ryujinx.Graphics.Shader/
//! Translation/EmitterContext.cs, Copyright (c) Ryujinx Team and Contributors
//! and Copyright (c) 2026 seedds.
//!
//! Plan a complete stage at once. Source references name previous rows so
//! labels, temporaries and shared constants retain object identity.
use std::mem::MaybeUninit;

// Pinned Instruction, StorageKind, IoVariable and ShaderStage values.
const ADD: i32 = 2;
const AND: i32 = 20;
const OR: i32 = 23;
const BRANCH: i32 = 24;
const IF_FALSE: i32 = 25;
const IF_TRUE: i32 = 26;
const CLAMP: i32 = 29;
const EQ: i32 = 32;
const GT: i32 = 33;
const GE: i32 = 34;
const GE_U32: i32 = 35;
const LT: i32 = 37;
const LE: i32 = 38;
const NE: i32 = 41;
const FLOAT_TO_U32: i32 = 46;
const DISCARD: i32 = 57;
const EMIT: i32 = 59;
const END: i32 = 60;
const FMA: i32 = 68;
const LOAD: i32 = 79;
const MARK: i32 = 88;
const MIN_U32: i32 = 93;
const MUL: i32 = 95;
const RETURN: i32 = 102;
const SHL: i32 = 104;
const SHR_U32: i32 = 106;
const STORE: i32 = 113;
const SUB: i32 = 114;
const SAMPLE: i32 = 116;
const FP32: i32 = 1 << 16;

const INPUT: i32 = 1;
const OUTPUT: i32 = 3;
const CBUF: i32 = 5;
const STORAGE: i32 = 6;
const LOCAL: i32 = 7;
const BASE_INSTANCE: i32 = 3;
const BASE_VERTEX: i32 = 4;
const FRAGMENT_COORD: i32 = 9;
const COLOR: i32 = 10;
const DEPTH: i32 = 11;
const GLOBAL_ID: i32 = 15;
const INSTANCE_INDEX: i32 = 17;
const POINT_SIZE: i32 = 22;
const POSITION: i32 = 23;
const USER: i32 = 38;
const VERTEX_INDEX: i32 = 40;
const VIEWPORT_MASK: i32 = 42;
const VERTEX: i32 = 1;
const GEOMETRY: i32 = 4;

// Non-IR records materialize shared operands or request an attribute load.
const LABEL: i32 = -1;
const REGISTER: i32 = -2;
const CONSTANT: i32 = -3;
const ATTRIBUTE: i32 = -4;
const NONE: i32 = -1;
const TEMP: i32 = -2;

#[derive(Clone, Copy)]
enum Source {
    Imm(i32),
    Ref(i32),
}
use Source::{Imm, Ref};

fn float(x: f32) -> Source {
    Imm(x.to_bits() as i32)
}

/// Walk color exports in write order. Every active render target reserves
/// four consecutive GPRs even when the channel mask is sparse.
pub(crate) fn fragment_colors(mask: i32, mut emit: impl FnMut(i32, i32, i32)) {
    let mut base = 0;
    for rt in 0..8 {
        let mut channels = (mask as u32 >> (4 * rt)) & 15;
        if channels == 0 {
            continue;
        }
        while channels != 0 {
            let component = channels.trailing_zeros() as i32;
            channels &= channels - 1;
            emit(rt, component, base + component);
        }
        base += 4;
    }
}

// Instruction, storage, destination, arity | reference mask, up to four sources.
// A nonnegative destination reuses a label. Ref(-1) is the shared TFE count.
pub(crate) type Row = [i32; 8];
struct Plan<'a> {
    rows: &'a mut [MaybeUninit<Row>],
    used: usize,
}
impl Plan<'_> {
    fn emit(&mut self, inst: i32, storage: i32, dest: i32, args: &[Source]) -> i32 {
        let index = self.used;
        self.used += 1;
        if let Some(slot) = self.rows.get_mut(index) {
            let mut row = [inst, storage, dest, args.len() as i32, 0, 0, 0, 0];
            for (i, &arg) in args.iter().enumerate() {
                row[4 + i] = match arg {
                    Imm(n) => n,
                    Ref(id) => {
                        row[3] |= 8 << i;
                        id
                    }
                };
            }
            slot.write(row);
        }
        index as i32
    }

    fn value(&mut self, kind: i32, value: i32) -> Source {
        Ref(self.emit(kind, value, NONE, &[]))
    }

    fn alu(&mut self, inst: i32, args: &[Source]) -> Source {
        Ref(self.emit(inst, 0, TEMP, args))
    }

    fn load(&mut self, storage: i32, args: &[Source]) -> Source {
        Ref(self.emit(LOAD, storage, TEMP, args))
    }

    fn store(&mut self, storage: i32, args: &[Source]) {
        self.emit(STORE, storage, NONE, args);
    }

    fn label(&mut self) -> i32 {
        self.emit(LABEL, 0, NONE, &[])
    }

    fn mark(&mut self, label: i32) {
        self.emit(MARK, 0, label, &[]);
    }

    fn bounds(&mut self, index: Source, count: Source) {
        let outside = self.alu(GE_U32, &[index, count]);
        let valid = self.label();
        self.emit(IF_FALSE, 0, valid, &[outside]);
        self.emit(RETURN, 0, NONE, &[]);
        self.mark(valid);
    }

    fn start(&mut self, params: &[i32]) -> Option<()> {
        let &[
            stage,
            point,
            cb,
            vertices,
            vr,
            ir,
            remap,
            count,
            indices,
            open,
            data,
            stride,
            ref defaults @ ..,
        ] = params
        else {
            return None;
        };
        if !(0..=6).contains(&vertices) || stride > self.rows.len() as i32 {
            return None;
        }
        if stage == VERTEX {
            self.store(OUTPUT, &[Imm(POINT_SIZE), Imm(point)]);
        }
        let vertex = self.load(INPUT, &[Imm(GLOBAL_ID), Imm(0)]);
        let n = self.load(CBUF, &[Imm(cb), Imm(i32::from(stage != VERTEX)), Imm(0)]);
        self.bounds(vertex, n);

        let instance = self.load(INPUT, &[Imm(GLOBAL_ID), Imm(1)]);
        let instances = self.load(CBUF, &[Imm(cb), Imm(0), Imm(1)]);
        let first = self.load(CBUF, &[Imm(cb), Imm(0), Imm(2)]);
        let base = self.load(CBUF, &[Imm(cb), Imm(0), Imm(3)]);
        let ib = self.load(CBUF, &[Imm(cb), Imm(1), Imm(3)]);
        self.bounds(instance, instances);

        if stage == VERTEX {
            let addr = self.alu(ADD, &[ib, vertex]);
            let index = Ref(self.emit(SAMPLE, 0, TEMP, &[addr]));
            let v = self.alu(ADD, &[first, index]);
            self.store(LOCAL, &[Imm(vr), v]);
            let i = self.alu(ADD, &[base, instance]);
            self.store(LOCAL, &[Imm(ir), i]);
        } else if stage == GEOMETRY {
            let base = self.alu(MUL, &[vertex, Imm(vertices)]);
            for i in 0..vertices {
                let address = self.alu(ADD, &[base, Imm(i)]);
                let index = Ref(self.emit(SAMPLE, 1, TEMP, &[address]));
                self.store(LOCAL, &[Imm(remap), Imm(i), index]);
            }
            self.store(LOCAL, &[Imm(count), Imm(0)]);
            self.store(LOCAL, &[Imm(indices), Imm(0)]);
            if stride >= 0 {
                self.store(LOCAL, &[Imm(open), Imm(0)]);
                for i in 0..stride {
                    self.store(LOCAL, &[Imm(data), Imm(i), float(0.)]);
                }
                for &offset in defaults {
                    self.store(LOCAL, &[Imm(data), Imm(offset), float(1.)]);
                }
            }
        }
        Some(())
    }

    fn discard_unless(&mut self, cond: Source) {
        let pass = self.label();
        self.emit(IF_TRUE, 0, pass, &[cond]);
        self.emit(DISCARD, 0, NONE, &[]);
        self.mark(pass);
    }

    fn dither(&mut self) {
        let x = self.load(INPUT, &[Imm(FRAGMENT_COORD), Imm(0)]);
        let y = self.load(INPUT, &[Imm(FRAGMENT_COORD), Imm(1)]);
        let x = self.alu(FLOAT_TO_U32, &[x]);
        let x = self.alu(AND, &[x, Imm(1)]);
        let y = self.alu(FLOAT_TO_U32, &[y]);
        let y = self.alu(AND, &[y, Imm(1)]);
        let y = self.alu(SHL, &[y, Imm(1)]);
        let xy = self.alu(OR, &[x, y]);
        let alpha = self.value(REGISTER, 3);
        let alpha = self.alu(FP32 | CLAMP, &[alpha, float(0.), float(1.)]);
        let scaled = self.alu(FP32 | MUL, &[alpha, float(8.)]);
        let scaled = self.alu(FLOAT_TO_U32, &[scaled]);
        let quantized = self.alu(MIN_U32, &[scaled, Imm(7)]);
        let shift = self.alu(SHL, &[quantized, Imm(2)]);
        let shift = self.alu(OR, &[shift, xy]);
        // Four pixel parities per alpha level, eight alpha levels.
        let bits = self.alu(SHR_U32, &[Imm(0xfbb9_9110u32 as i32), shift]);
        let opaque = self.alu(AND, &[bits, Imm(1)]);
        self.discard_unless(opaque);
    }

    fn fragment(&mut self, [mask, dither, bgra, depth, test, reference]: [i32; 6]) -> bool {
        if dither != 0 && mask & 8 != 0 {
            self.dither();
        }
        if depth >= 0 {
            let z = self.value(REGISTER, depth);
            self.store(OUTPUT, &[Imm(DEPTH), z]);
        }
        if test == 1 {
            self.emit(DISCARD, 0, NONE, &[]);
            return false;
        }
        if test != 8 && mask & 8 != 0 {
            let compare = match test {
                2 => LT,
                3 => EQ,
                4 => LE,
                5 => GT,
                6 => NE,
                7 => GE,
                _ => 0,
            };
            let alpha = self.value(REGISTER, 3);
            let pass = self.alu(FP32 | compare, &[alpha, Imm(reference)]);
            self.discard_unless(pass);
        }
        fragment_colors(mask, |rt, c, register| {
            let src = self.value(REGISTER, register);
            let color = [Imm(COLOR), Imm(rt), Imm(c), src];
            if bgra == 0 && c & 1 == 0 {
                let swap = self.load(CBUF, &[Imm(0), Imm(1), Imm(rt)]);
                let blue = self.label();
                let done = self.label();
                self.emit(IF_TRUE, 0, blue, &[swap]);
                self.store(OUTPUT, &color);
                self.emit(BRANCH, 0, done, &[]);
                self.mark(blue);
                self.store(OUTPUT, &[Imm(COLOR), Imm(rt), Imm(2 - c), src]);
                self.mark(done);
            } else {
                self.store(OUTPUT, &color);
            }
        });
        true
    }

    fn copy_vertex(&mut self, vertex: i32, slot: Option<i32>) {
        // Preserve the original four loads followed by four stores.
        let mut values = [Imm(0); 4];
        for (c, value) in values.iter_mut().enumerate() {
            let v = Imm(vertex);
            let c = Imm(c as i32);
            *value = match slot {
                None => self.load(INPUT, &[Imm(POSITION), v, c]),
                Some(i) => self.load(INPUT, &[Imm(USER), Imm(i), v, c]),
            };
        }
        for (c, value) in values.into_iter().enumerate() {
            let c = Imm(c as i32);
            match slot {
                None => self.store(OUTPUT, &[Imm(POSITION), c, value]),
                Some(i) => self.store(OUTPUT, &[Imm(USER), Imm(i), c, value]),
            }
        }
    }

    fn geometry(&mut self, topology: i32, viewport: i32, masks: &[i32]) -> Option<()> {
        let vertices: &[i32] = match topology {
            1 => &[0, 1],
            2 => &[1, 2],
            3 => &[0, 1, 2],
            4 => &[0, 2, 4],
            _ => &[0],
        };
        if masks.len() != vertices.len() {
            return None;
        }
        let culled = (viewport != 0).then(|| {
            let label = self.label();
            let mask = self.load(OUTPUT, &[Imm(VIEWPORT_MASK), Imm(0)]);
            let empty = self.alu(EQ, &[mask, Imm(0)]);
            self.emit(IF_TRUE, 0, label, &[empty]);
            label
        });
        for (&vertex, &mask) in vertices.iter().zip(masks) {
            self.copy_vertex(vertex, None);
            let mut attrs = mask as u32;
            while attrs != 0 {
                self.copy_vertex(vertex, Some(attrs.trailing_zeros() as i32));
                attrs &= attrs - 1;
            }
            self.emit(EMIT, 0, NONE, &[]);
        }
        self.emit(END, 0, NONE, &[]);
        if let Some(label) = culled {
            self.mark(label);
        }
        Some(())
    }

    fn vertex_return(&mut self, [cb, buffer, data, stride]: [i32; 4]) -> Option<()> {
        if stride > self.rows.len() as i32 / 3 {
            return None;
        }
        let count = self.load(CBUF, &[Imm(cb), Imm(0), Imm(0)]);
        let vertex = self.load(INPUT, &[Imm(GLOBAL_ID), Imm(0)]);
        let instance = self.load(INPUT, &[Imm(GLOBAL_ID), Imm(1)]);
        let base = self.alu(MUL, &[instance, count]);
        let index = self.alu(ADD, &[base, vertex]);
        let base = self.alu(MUL, &[index, Imm(stride)]);
        for offset in 0..stride {
            let addr = self.alu(ADD, &[base, Imm(offset)]);
            let value = self.load(LOCAL, &[Imm(data), Imm(offset)]);
            self.store(STORAGE, &[Imm(buffer), Imm(0), addr, value]);
        }
        Some(())
    }

    fn geometry_return(&mut self, [cb, buffer, counter, fixed, stride, threads]: [i32; 6]) {
        let head = self.label();
        let exit = self.label();
        self.mark(head);
        let written = self.load(LOCAL, &[Imm(counter)]);
        let full = self.alu(GE_U32, &[written, Imm(stride)]);
        self.emit(IF_TRUE, 0, exit, &[full]);
        let primitive = self.load(INPUT, &[Imm(GLOBAL_ID), Imm(0)]);
        let instance = self.load(INPUT, &[Imm(GLOBAL_ID), Imm(1)]);
        let invocation = self.load(INPUT, &[Imm(GLOBAL_ID), Imm(2)]);
        let count = self.load(CBUF, &[Imm(cb), Imm(fixed), Imm(0)]);
        let base = self.alu(MUL, &[instance, count]);
        let id = self.alu(ADD, &[base, primitive]);
        let base = self.alu(MUL, &[id, Imm(stride.wrapping_mul(threads))]);
        let offset = self.alu(MUL, &[invocation, Imm(stride)]);
        let addr = self.alu(ADD, &[base, offset]);
        let addr = self.alu(ADD, &[addr, written]);
        self.store(STORAGE, &[Imm(buffer), Imm(0), addr, Imm(-1)]);
        let next = self.alu(ADD, &[written, Imm(1)]);
        self.store(LOCAL, &[Imm(counter), next]);
        self.emit(BRANCH, 0, head, &[]);
        self.mark(exit);
    }

    fn adjust_position(&mut self, viewport: i32, depth: i32) {
        if viewport != 0 {
            let x = self.load(OUTPUT, &[Imm(POSITION), Imm(0)]);
            let y = self.load(OUTPUT, &[Imm(POSITION), Imm(1)]);
            let sx = self.load(CBUF, &[Imm(0), Imm(2), Imm(0)]);
            let sy = self.load(CBUF, &[Imm(0), Imm(2), Imm(1)]);
            let minus_one = self.value(CONSTANT, (-1f32).to_bits() as i32);
            for (axis, pos, scale) in [(0, x, sx), (1, y, sy)] {
                let adjusted = self.alu(FP32 | FMA, &[pos, scale, minus_one]);
                self.store(OUTPUT, &[Imm(POSITION), Imm(axis), adjusted]);
            }
        }
        if depth != 0 {
            let z = self.load(OUTPUT, &[Imm(POSITION), Imm(2)]);
            let w = self.load(OUTPUT, &[Imm(POSITION), Imm(3)]);
            let half_w = self.alu(FP32 | MUL, &[w, float(0.5)]);
            let adjusted = self.alu(FP32 | FMA, &[z, float(0.5), half_w]);
            self.store(OUTPUT, &[Imm(POSITION), Imm(2), adjusted]);
        }
    }

    fn feedback(&mut self, slot: i32, stride: i32, binding: i32, locations: &[u8]) {
        let base = self.load(CBUF, &[Imm(0), Imm(6), Imm(slot)]);
        let vertex_base = self.load(INPUT, &[Imm(BASE_VERTEX)]);
        let instance_base = self.load(INPUT, &[Imm(BASE_INSTANCE)]);
        let vertex = self.load(INPUT, &[Imm(VERTEX_INDEX)]);
        let instance = self.load(INPUT, &[Imm(INSTANCE_INDEX)]);
        let v = self.alu(SUB, &[vertex, vertex_base]);
        let i = self.alu(SUB, &[instance, instance_base]);
        let first = self.alu(MUL, &[i, Ref(-1)]);
        let index = self.alu(ADD, &[first, v]);
        let offset = self.alu(MUL, &[index, Imm(stride / 4)]);
        let address = self.alu(ADD, &[base, offset]);
        for (i, &location) in locations.iter().enumerate() {
            if location == 0xff {
                continue;
            }
            let off = self.alu(ADD, &[address, Imm(i as i32)]);
            let value = self.value(ATTRIBUTE, i32::from(location) * 4);
            self.store(STORAGE, &[Imm(binding), Imm(0), off, value]);
        }
    }

    fn run(&mut self, params: &[i32], locations: &[u8]) -> Option<bool> {
        match *params {
            [0, ref header @ ..] => self.start(header)?,
            [1, mask, dither, bgra, depth, test, reference] => {
                return Some(self.fragment([mask, dither, bgra, depth, test, reference]));
            }
            [2, topology, viewport, ref masks @ ..] => self.geometry(topology, viewport, masks)?,
            [3, cb, buffer, data, stride] => self.vertex_return([cb, buffer, data, stride])?,
            [4, cb, buffer, counter, fixed, stride, threads] => {
                self.geometry_return([cb, buffer, counter, fixed, stride, threads]);
            }
            [5, viewport, depth] => self.adjust_position(viewport, depth),
            [6, slot, stride, binding] => self.feedback(slot, stride, binding, locations),
            _ => return None,
        }
        Some(true)
    }
}

/// Return the initialized prefix and whether the epilogue can return.
/// Inline scratch handles ordinary shaders. Geometry may supply a larger arena.
pub(crate) fn stage_rows<'a>(
    params: &[i32],
    locations: &[u8],
    rows: &'a mut [MaybeUninit<Row>],
) -> Option<(bool, &'a [Row])> {
    let mut plan = Plan { rows, used: 0 };
    let keep = plan.run(params, locations)?;
    let prefix = plan.rows.get(..plan.used)?;
    // SAFETY: emit writes every in-bounds record in order, and get checked
    // that all records in this contiguous prefix fit the destination.
    Some((keep, unsafe { prefix.assume_init_ref() }))
}

/// Returns the number of rows, complemented for unconditional fragment discard.
/// An inconsistent request or undersized destination returns i32::MIN.
///
/// # Safety
/// Input spans must be initialized and pinned for the declared lengths.
/// Output must be writable for `capacity` rows and disjoint from both inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_emitter_context(
    params: *const i32,
    words: i32,
    locations: *const u8,
    count: i32,
    rows: *mut MaybeUninit<Row>,
    capacity: i32,
) -> i32 {
    if params.is_null() || words <= 0 || rows.is_null() || capacity <= 0 || count < 0 {
        return i32::MIN;
    }
    let locations = if count == 0 {
        &[]
    } else if locations.is_null() {
        return i32::MIN;
    } else {
        // SAFETY: The managed caller pins the varying span for this call.
        unsafe { std::slice::from_raw_parts(locations, count as usize) }
    };
    // SAFETY: Managed inputs and the destination are separate checked spans.
    let params = unsafe { std::slice::from_raw_parts(params, words as usize) };
    let rows = unsafe { std::slice::from_raw_parts_mut(rows, capacity as usize) };
    match stage_rows(params, locations, rows) {
        Some((keep, prefix)) => {
            let n = prefix.len() as i32;
            if keep { n } else { !n }
        }
        _ => i32::MIN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(spec: &[i32], locations: &[u8], out: &mut [Row]) -> i32 {
        // SAFETY: All three slices remain disjoint and valid for the call.
        unsafe {
            feo_ryu_emitter_context(
                spec.as_ptr(),
                spec.len() as i32,
                locations.as_ptr(),
                locations.len() as i32,
                out.as_mut_ptr().cast(),
                out.len() as i32,
            )
        }
    }

    fn plan(spec: &[i32], locations: &[u8], capacity: usize) -> (bool, Vec<Row>) {
        let mut rows = vec![[0; 8]; capacity];
        let result = call(spec, locations, &mut rows);
        assert_ne!(result, i32::MIN);
        rows.truncate(if result < 0 { !result } else { result } as usize);
        for (index, row) in rows.iter().enumerate() {
            if row[2] >= 0 {
                let dest = row[2] as usize;
                assert!(dest < index);
                assert_eq!(rows[dest][0], LABEL);
            }
            let arity = (row[3] & 7) as usize;
            assert!(arity <= 4);
            for (i, &id) in row[4..4 + arity].iter().enumerate() {
                if row[3] & (8 << i) != 0 {
                    if id == -1 {
                        assert_eq!(spec[0], 6);
                    } else {
                        assert!((id as usize) < index);
                        let source = &rows[id as usize];
                        assert!(
                            source[2] == TEMP
                                || matches!(source[0], REGISTER | CONSTANT | ATTRIBUTE)
                        );
                    }
                }
            }
        }
        (result >= 0, rows)
    }

    #[test]
    fn sparse_colors_alpha_and_depth() {
        for seed in 0..512_i32 {
            let mask = if seed == 0 {
                -1
            } else {
                seed.wrapping_mul(0x6123_4567)
            };
            let test = 8 - (seed % 8);
            let bgra = (seed >> 3) & 1;
            let depth = if seed % 11 == 1 { -1 } else { 33 };
            let dither = i32::from(seed % 3 != 1);
            let capacity = if bgra != 0 { 96 } else { 224 };
            let (keep, rows) = plan(&[1, mask, dither, bgra, depth, test, seed], &[], capacity);
            assert_eq!(keep, test != 1);
            let has_alpha = mask & 8 != 0;
            let discards = usize::from(has_alpha && dither != 0)
                + usize::from(test == 1 || (test != 8 && has_alpha));
            assert_eq!(rows.iter().filter(|r| r[0] == DISCARD).count(), discards);
            let mut stores = rows.iter().filter(|r| r[0] == STORE);
            if depth >= 0 {
                let row = stores.next().unwrap();
                assert_eq!(row[4], DEPTH);
                assert_eq!(rows[row[5] as usize][1], depth);
            }
            if keep {
                let mut base = 0;
                for target in 0..8 {
                    let channels = (mask >> (target * 4)) & 15;
                    for c in 0..4 {
                        if channels & (1 << c) == 0 {
                            continue;
                        }
                        let store = stores.next().unwrap();
                        assert_eq!(store[4..7], [COLOR, target, c]);
                        assert_eq!(rows[store[7] as usize][..2], [REGISTER, base + c]);
                        if bgra == 0 && matches!(c, 0 | 2) {
                            assert_eq!(
                                stores.next().unwrap()[4..],
                                [COLOR, target, 2 - c, store[7]]
                            );
                        }
                    }
                    if channels != 0 {
                        base += 4;
                    }
                }
            }
            assert!(stores.next().is_none());
        }
    }

    #[test]
    fn geometry_adjacency_and_sparse_attributes() {
        let vertices: [&[i32]; 5] = [&[0], &[0, 1], &[1, 2], &[0, 1, 2], &[0, 2, 4]];
        for seed in 0..320_i32 {
            let topology = seed % 5;
            let expected = vertices[topology as usize];
            let mask = seed.wrapping_mul(0x4576_0701);
            let spec = [2, topology, seed & 1, mask, !mask, -1];
            let (_, rows) = plan(&spec[..3 + expected.len()], &[], 801);
            let mut position = rows.iter().filter(|r| r[0] == LOAD && r[4] == POSITION);
            for (i, &vertex) in expected.iter().enumerate() {
                for c in 0..4 {
                    assert_eq!(position.next().unwrap()[5..7], [vertex, c]);
                }
                let indices: Vec<i32> = rows
                    .iter()
                    .filter(|r| r[0] == LOAD && r[4] == USER && r[6] == vertex && r[7] == 0)
                    .map(|r| r[5])
                    .collect();
                assert_eq!(
                    indices,
                    (0..32)
                        .filter(|k| spec[3 + i] & (1 << k) != 0)
                        .collect::<Vec<_>>()
                );
            }
            assert!(position.next().is_none());
            assert_eq!(rows.iter().filter(|r| r[0] == EMIT).count(), expected.len());
            assert_eq!(
                rows.last().unwrap()[0],
                if seed & 1 == 0 { END } else { MARK }
            );
        }
    }

    #[test]
    fn compute_bounds_defaults_and_index_padding() {
        for seed in 0..300 {
            let stride = seed % 145;
            let vertices = 1 + seed % 6;
            for stage in [VERTEX, GEOMETRY] {
                let spec = [
                    0, stage, seed, 17, vertices, 20, 21, 22, 23, 24, 25, 26, stride, 3, 7,
                ];
                let (_, start) = plan(&spec, &[], 50 + stride as usize);
                assert_eq!(start.iter().filter(|r| r[0] == RETURN).count(), 2);
                let samples = if stage == VERTEX { 1 } else { vertices };
                assert_eq!(
                    start.iter().filter(|r| r[0] == SAMPLE).count(),
                    samples as usize
                );
                if stage == GEOMETRY {
                    assert_eq!(start.last().unwrap()[4..7], [26, 7, 1f32.to_bits() as i32]);
                }
            }
            let (_, stores) = plan(&[3, 17, 13, 26, stride], &[], 6 + 3 * stride as usize);
            for (i, group) in stores[6..].as_chunks::<3>().0.iter().enumerate() {
                assert_eq!(group[0][5], i as i32);
                assert_eq!(group[1][4..6], [26, i as i32]);
                assert_eq!(group[2][4..6], [13, 0]);
            }
            let (_, end) = plan(&[4, 17, 13, 24, seed & 1, stride, i32::MAX], &[], 24);
            assert!(
                end.iter()
                    .any(|r| r[0] == MUL && r[5] == stride.wrapping_mul(i32::MAX))
            );
            assert!(
                end.iter()
                    .any(|r| r[0] == STORE && r[1] == STORAGE && r[7] == -1)
            );
        }
    }

    #[test]
    fn vertex_feedback_preserves_holes_and_adjustments() {
        for seed in 0..256 {
            let locations = [0xff, seed as u8, 0xff, (255 - seed) as u8, 0];
            let (_, rows) = plan(&[6, seed & 3, seed - 21, 27], &locations, 26);
            assert_eq!(rows[9][5], (seed - 21) / 4);
            let mut locations_written = rows[11..].as_chunks::<3>().0.iter();
            for (i, &location) in locations.iter().enumerate() {
                if location != 255 {
                    let group = locations_written.next().unwrap();
                    assert_eq!(group[0][5], i as i32);
                    assert_eq!(group[1][..2], [ATTRIBUTE, i32::from(location) * 4]);
                    assert_eq!(group[2][4], 27);
                }
            }
            assert!(locations_written.next().is_none());
            let (_, adjust) = plan(&[5, seed & 1, seed & 2], &[], 14);
            assert_eq!(
                adjust.len(),
                9 * (seed & 1) as usize + 5 * ((seed >> 1) & 1) as usize
            );
        }
    }

    #[test]
    fn invalid_requests_and_undersized_output() {
        // Every channel written, including both paths of every red/blue swap.
        for (bgra, capacity) in [(0, 224), (1, 96)] {
            let (_, full) = plan(&[1, -1, 1, bgra, 33, 6, 123], &[], capacity);
            assert_eq!(full.len(), capacity - 3);
        }
        let mut rows = [[-123; 8]; 3];
        for spec in [
            &[][..],
            &[0],
            &[2, 4, 0, -1],
            &[3, 1, 2, 3, i32::MAX],
            &[5, 1, 1],
        ] {
            assert_eq!(call(spec, &[], &mut rows[..2]), i32::MIN);
            assert_eq!(rows[2], [-123; 8]);
        }
    }
}
