// SPDX-License-Identifier: MIT
//! Vertex and geometry compute lowering from Ryujinx.Graphics.Shader/
//! Translation/Transforms/{VertexToCompute,GeometryToCompute}.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//!
//! Temporary operands refer to earlier result rows. The native translator
//! streams one instruction at a time using the same plan as batch callers.

// Pinned Instruction, StorageKind and IoVariable values.
const ADD: i32 = 2;
const SELECT: i32 = 42;
const S32_TO_F32: i32 = 49;
const EMIT_VERTEX: i32 = 59;
const END_PRIMITIVE: i32 = 60;
const LOAD: i32 = 79;
const MUL: i32 = 95;
const SHL: i32 = 104;
const ASR: i32 = 105;
const STORE: i32 = 113;
const SAMPLE: i32 = 116;
const FP32: i32 = 1 << 16;
const INPUT: i32 = 1;
const OUTPUT: i32 = 3;
const CB: i32 = 5;
const SSBO: i32 = 6;
const LOCAL: i32 = 7;
const BASE_INSTANCE: i32 = 3;
const BASE_VERTEX: i32 = 4;
const GLOBAL_ID: i32 = 15;
const INSTANCE_ID: i32 = 16;
const INSTANCE_INDEX: i32 = 17;
const INVOCATION_ID: i32 = 18;
const PRIMITIVE_ID: i32 = 24;
const USER: i32 = 38;
const VERTEX_ID: i32 = 39;
const VERTEX_INDEX: i32 = 40;

// VertexInfoBufferField and AttributeType.
const VERTEX_COUNTS: i32 = 0;
const GEOMETRY_COUNTS: i32 = 1;
const STRIDES: i32 = 2;
const OFFSETS: i32 = 3;
const PACKED: i32 = 64;
const SIGNED_RGB10_A2: i32 = 128;
const SINT: i32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Layout {
    pub(crate) geometry: i32,
    pub(crate) fixed: i32,
    pub(crate) info: i32,
    pub(crate) vertex_buffer: i32,
    pub(crate) geometry_vertices: i32,
    pub(crate) geometry_indices: i32,
    pub(crate) vertex_data: i32,
    pub(crate) remap: i32,
    pub(crate) vertex_rate: i32,
    pub(crate) instance_rate: i32,
    pub(crate) vertex_count: i32,
    pub(crate) index_count: i32,
    pub(crate) input_words: i32,
    pub(crate) output_words: i32,
    pub(crate) threads: i32,
    pub(crate) max_vertices: i32,
    pub(crate) index_stride: i32,
}

pub(crate) type Request = [i32; 8];
pub(crate) type Row = [i32; 9];

// Destination tags.
const ORIGINAL: i32 = -1;
const NONE: i32 = 0;
const TEMP: i32 = 1;

#[derive(Clone, Copy)]
enum Arg {
    Imm(i32),
    Result(i32),
    Source(i32),
    Last,
}
use Arg::*;

struct Writer<'a> {
    layout: Layout,
    rows: &'a mut [Row],
    used: usize,
    owner: i32,
}

impl Writer<'_> {
    // Row = owner, instruction, storage (sample mask for textures), destination,
    // source count in bits 0..2, two bits per operand from bit 3, four payloads.
    fn emit(&mut self, inst: i32, storage: i32, dest: i32, args: &[Arg]) -> Arg {
        let id = self.used;
        self.used += 1;
        if let Some(row) = self.rows.get_mut(id) {
            *row = [
                self.owner,
                inst,
                storage,
                dest,
                args.len() as i32,
                0,
                0,
                0,
                0,
            ];
            for (i, &arg) in args.iter().enumerate() {
                let (kind, value) = match arg {
                    Imm(n) => (0, n),
                    Result(n) => (1, n),
                    Source(n) => (2, n),
                    Last => (3, 0),
                };
                row[4] |= kind << (3 + 2 * i);
                row[5 + i] = value;
            }
        }
        Result(id as i32)
    }

    fn calc(&mut self, inst: i32, a: Arg, b: Arg) -> Arg {
        self.emit(inst, 0, TEMP, &[a, b])
    }

    fn global(&mut self, axis: i32, dest: i32) -> Arg {
        self.emit(LOAD, INPUT, dest, &[Imm(GLOBAL_ID), Imm(axis)])
    }

    fn counts(&mut self, field: i32, component: i32, dest: i32) -> Arg {
        self.emit(
            LOAD,
            CB,
            dest,
            &[Imm(self.layout.info), Imm(field), Imm(component)],
        )
    }

    fn local(&mut self, memory: i32) -> Arg {
        self.emit(LOAD, LOCAL, TEMP, &[Imm(memory)])
    }

    fn word(&mut self, base: Arg, offset: i32) -> Arg {
        if offset == 0 {
            base
        } else {
            self.calc(ADD, base, Imm(offset))
        }
    }

    fn attr_info(&mut self, field: i32, location: i32, component: i32) -> Arg {
        self.emit(
            LOAD,
            CB,
            TEMP,
            &[
                Imm(self.layout.info),
                Imm(field),
                Imm(location),
                Imm(component),
            ],
        )
    }

    fn attribute(&mut self, location: i32, component: i32, ty: i32) {
        let packed = ty & PACKED != 0;
        let signed = packed && ty & SIGNED_RGB10_A2 != 0;
        let vertex = self.local(self.layout.vertex_rate);
        let instance = self.local(self.layout.instance_rate);
        let offset = self.attr_info(OFFSETS, location, 0);
        let rate = self.attr_info(OFFSETS, location, 1);
        let index = self.emit(SELECT, 0, TEMP, &[rate, instance, vertex]);
        let stride = self.attr_info(STRIDES, location, 0);
        let base = self.calc(MUL, index, stride);
        let address = self.calc(ADD, offset, base);
        let address = if packed {
            address
        } else {
            self.word(address, component)
        };
        let mask = if packed {
            1i32.wrapping_shl(component as u32)
        } else {
            1
        };
        let masked = !packed && component > 0;
        let dst = if signed || masked { TEMP } else { ORIGINAL };
        let sample = self.emit(SAMPLE, mask, dst, &[address]);
        if signed {
            let bits = if component == 3 { 2 } else { 10 };
            let shift = Imm(32 - bits);
            let left = self.calc(SHL, sample, shift);
            let normalize = ty & !(PACKED | SIGNED_RGB10_A2) != SINT;
            let dst = if normalize { TEMP } else { ORIGINAL };
            let extended = self.emit(ASR, 0, dst, &[left, shift]);
            if normalize {
                let float = self.emit(S32_TO_F32, 0, TEMP, &[extended]);
                let scale = 1.0f32 / (1u32 << (bits - 1)) as f32;
                self.emit(
                    FP32 | MUL,
                    0,
                    ORIGINAL,
                    &[float, Imm(scale.to_bits() as i32)],
                );
            }
        } else if masked {
            let exists = self.attr_info(STRIDES, location, component);
            let fallback = if component == 3 {
                1f32.to_bits() as i32
            } else {
                0
            };
            self.emit(SELECT, 0, ORIGINAL, &[exists, sample, Imm(fallback)]);
        }
    }

    fn vertex(&mut self, io: i32, location: i32, component: i32, ty: i32) {
        match io {
            BASE_INSTANCE | BASE_VERTEX => {
                self.counts(
                    VERTEX_COUNTS,
                    if io == BASE_INSTANCE { 3 } else { 2 },
                    ORIGINAL,
                );
            }
            INSTANCE_ID => {
                self.global(1, ORIGINAL);
            }
            INSTANCE_INDEX | VERTEX_ID | VERTEX_INDEX => {
                let instance = io == INSTANCE_INDEX;
                let base = self.counts(VERTEX_COUNTS, if instance { 3 } else { 2 }, TEMP);
                let id = if instance {
                    self.global(1, TEMP)
                } else {
                    self.local(self.layout.vertex_rate)
                };
                self.emit(ADD, 0, ORIGINAL, &[base, id]);
            }
            USER => self.attribute(location, component, ty),
            _ => self.unmapped(io),
        }
    }

    fn unmapped(&mut self, io: i32) {
        // Global ID and subgroup masks remain valid compute inputs.
        if !matches!(io, GLOBAL_ID | 26..=31) {
            self.emit(0, INPUT, NONE, &[]);
        }
    }

    fn geometry_input(&mut self, io: i32, mapped: bool, offset: i32) {
        let l = self.layout;
        if mapped {
            let count = self.counts(VERTEX_COUNTS, 0, TEMP);
            let source = Source(if io == USER { 2 } else { 1 });
            let vertex = self.emit(LOAD, LOCAL, TEMP, &[Imm(l.remap), source]);
            let instance = self.global(1, TEMP);
            let base = self.calc(MUL, instance, count);
            let index = self.calc(ADD, base, vertex);
            let start = self.calc(MUL, index, Imm(l.input_words));
            let address = self.word(start, offset);
            self.emit(
                LOAD,
                SSBO,
                ORIGINAL,
                &[Imm(l.vertex_buffer), Imm(0), address],
            );
        } else {
            match io {
                INVOCATION_ID => {
                    self.global(2, ORIGINAL);
                }
                PRIMITIVE_ID => {
                    self.primitive(ORIGINAL);
                }
                _ => self.unmapped(io),
            }
        }
    }

    fn primitive(&mut self, dest: i32) -> Arg {
        // A split fixed-input draw uses draw-wide primitive IDs when read
        // by the guest, but dispatch-local IDs when allocating its outputs.
        let fixed = self.layout.fixed != 0;
        if fixed && dest == ORIGINAL {
            let id = self.global(0, TEMP);
            let base = self.counts(GEOMETRY_COUNTS, 1, TEMP);
            return self.emit(ADD, 0, dest, &[id, base]);
        }
        let count = self.counts(
            if fixed {
                GEOMETRY_COUNTS
            } else {
                VERTEX_COUNTS
            },
            0,
            TEMP,
        );
        let x = self.global(0, TEMP);
        let y = self.global(1, TEMP);
        let base = self.calc(MUL, y, count);
        self.emit(ADD, 0, dest, &[base, x])
    }

    fn allocate(&mut self, counter: i32, stride: i32) -> Arg {
        let old = self.local(counter);
        let new = self.calc(ADD, old, Imm(1));
        self.emit(STORE, LOCAL, NONE, &[Imm(counter), new]);
        let primitive = self.primitive(TEMP);
        let base = self.calc(MUL, primitive, Imm(stride));
        let id = self.global(2, TEMP);
        let invocation = self.calc(MUL, id, Imm(stride / self.layout.threads));
        let combined = self.calc(ADD, base, invocation);
        self.calc(ADD, combined, old)
    }

    fn geometry_output(&mut self, emit_vertex: bool) {
        let l = self.layout;
        let vertex = if emit_vertex {
            self.allocate(l.vertex_count, l.max_vertices.wrapping_mul(l.threads))
        } else {
            Imm(-1)
        };
        let index = self.allocate(l.index_count, l.index_stride);
        self.emit(
            STORE,
            SSBO,
            NONE,
            &[Imm(l.geometry_indices), Imm(0), index, vertex],
        );
        if emit_vertex {
            let base = self.calc(MUL, vertex, Imm(l.output_words));
            for offset in 0..l.output_words {
                let address = self.word(base, offset);
                let value = self.emit(LOAD, LOCAL, TEMP, &[Imm(l.vertex_data), Imm(offset)]);
                self.emit(
                    STORE,
                    SSBO,
                    NONE,
                    &[Imm(l.geometry_vertices), Imm(0), address, value],
                );
            }
            // With no vertex words the original pass returns the old node.
            if l.output_words == 0 {
                self.emit(-1, 0, NONE, &[]);
            }
        }
    }

    fn lower(
        &mut self,
        [inst, storage, io, location, component, ty, mapped, offset]: Request,
    ) -> bool {
        let l = self.layout;
        match (inst, storage) {
            (LOAD, INPUT) if l.geometry != 0 => self.geometry_input(io, mapped != 0, offset),
            (LOAD, INPUT) => self.vertex(io, location, component, ty),
            (LOAD | STORE, OUTPUT) => {
                let args = [Imm(l.vertex_data), Imm(offset), Last];
                if mapped == 0 {
                    self.emit(0, OUTPUT, NONE, &[]);
                } else if inst == STORE {
                    self.emit(STORE, LOCAL, NONE, &args);
                } else {
                    self.emit(LOAD, LOCAL, ORIGINAL, &args[..2]);
                }
            }
            (EMIT_VERTEX | END_PRIMITIVE, _) if l.geometry != 0 => {
                if l.threads <= 0
                    || l.output_words < 0
                    || (inst == EMIT_VERTEX
                        && l.output_words as usize > self.rows.len().saturating_sub(self.used))
                {
                    return false;
                }
                self.geometry_output(inst == EMIT_VERTEX);
            }
            _ => {}
        }
        self.used <= self.rows.len()
    }
}

/// The native translator can replay a row immediately. Keep the temporary
/// indices local to one instruction so a shader with many EmitVertex ops
/// never needs scratch space proportional to its expanded instruction count.
pub(crate) fn plan(layout: Layout, request: Request, rows: &mut [Row]) -> Option<usize> {
    let mut writer = Writer {
        layout,
        rows,
        used: 0,
        owner: 0,
    };
    writer.lower(request).then_some(writer.used)
}

/// Plan all affected IR nodes of a function. Returns the number of rows, or
/// -1 for invalid layout or insufficient capacity (discard the entire plan).
///
/// # Safety
/// The caller pins the layout, `count` readable eight-word requests and a
/// disjoint, initialized writable buffer of `capacity` nine-word rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_geometry_lower(
    layout: *const Layout,
    requests: *const Request,
    count: i32,
    rows: *mut Row,
    capacity: i32,
) -> i32 {
    if layout.is_null() || requests.is_null() || rows.is_null() || count < 0 || capacity < 0 {
        return -1;
    }
    // SAFETY: The bridge pins initialized input and exclusive output spans.
    let (layout, requests, rows) = unsafe {
        (
            *layout,
            std::slice::from_raw_parts(requests, count as usize),
            std::slice::from_raw_parts_mut(rows, capacity as usize),
        )
    };
    let mut writer = Writer {
        layout,
        rows,
        used: 0,
        owner: 0,
    };
    for (i, &req) in requests.iter().enumerate() {
        writer.owner = i as i32;
        if !writer.lower(req) {
            return -1;
        }
    }
    writer.used as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(layout: &Layout, requests: &[Request], rows: &mut [Row]) -> i32 {
        // SAFETY: All three spans are disjoint, initialized, and sized here.
        unsafe {
            feo_ryu_geometry_lower(
                layout,
                requests.as_ptr(),
                requests.len() as i32,
                rows.as_mut_ptr(),
                rows.len() as i32,
            )
        }
    }

    #[test]
    fn vertex_fetch_masks_and_signed_normalization() {
        let layout = Layout {
            info: 18,
            vertex_rate: 17,
            instance_rate: 9,
            ..Layout::default()
        };
        for n in 0..512 {
            let location = n % 32;
            let component = (n / 32) % 4;
            let ty = [
                0,
                PACKED,
                PACKED | SIGNED_RGB10_A2,
                PACKED | SIGNED_RGB10_A2 | SINT,
            ][n as usize / 128];
            let mut rows = [[0; 9]; 14];
            let size = run(
                &layout,
                &[[LOAD, INPUT, USER, location, component, ty, 0, 0]],
                &mut rows,
            );
            assert!((9..=13).contains(&size));
            let rows = &rows[..size as usize];
            assert_eq!(&rows[2][5..], &[18, OFFSETS, location, 0]);
            assert_eq!(&rows[3][5..], &[18, OFFSETS, location, 1]);
            assert_eq!(&rows[4][5..8], &[3, 1, 0]);
            assert_eq!(&rows[5][5..], &[18, STRIDES, location, 0]);
            let sample = rows.iter().position(|r| r[1] == SAMPLE).unwrap();
            let last = rows.last().unwrap();
            assert_eq!(last[3], ORIGINAL);
            if ty == 0 {
                assert_eq!(rows[sample][2], 1);
                if component == 0 {
                    assert_eq!(last[1], SAMPLE);
                } else {
                    assert_eq!(rows[8][6], component);
                    assert_eq!(&rows[10][5..], &[18, STRIDES, location, component]);
                    assert_eq!(last[1], SELECT);
                    assert_eq!(last[7], if component == 3 { 0x3f800000 } else { 0 });
                }
            } else {
                assert_eq!(sample, 8);
                assert_eq!(rows[sample][2], 1 << component);
                if ty == PACKED {
                    assert_eq!(last[1], SAMPLE);
                } else {
                    let shift = if component == 3 { 30 } else { 22 };
                    assert_eq!((rows[9][1], rows[9][6]), (SHL, shift));
                    assert_eq!((rows[10][1], rows[10][6]), (ASR, shift));
                    if ty & SINT != 0 {
                        assert_eq!(last[1], ASR);
                    } else {
                        assert_eq!(last[1], MUL | FP32);
                        assert_eq!(
                            last[6],
                            if component == 3 {
                                0x3f000000
                            } else {
                                0x3b000000
                            }
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn execute_geometry_rows_against_dispatch_address_equations() {
        let input = [LOAD, INPUT, PRIMITIVE_ID, 0, 0, 0, 0, 0];
        let emit = [EMIT_VERTEX, 0, 0, 0, 0, 0, 0, 0];
        let end = [END_PRIMITIVE, 0, 0, 0, 0, 0, 0, 0];
        for n in 0..512 {
            let width = 1 + n % 144;
            let threads = 1 + n % 32;
            let vertices = 1 + n % 97;
            let index_words = vertices * 2;
            let fixed = n % 2;
            let layout = Layout {
                geometry: 1,
                fixed,
                threads,
                max_vertices: vertices,
                index_stride: index_words * threads,
                geometry_indices: 11,
                geometry_vertices: 12,
                vertex_count: 1,
                index_count: 2,
                vertex_data: 3,
                output_words: width,
                ..Layout::default()
            };
            let x = n % 17;
            let y = n % 3;
            let z = (n / 9) % threads;
            let primitive = x + y * if fixed == 1 { 17 } else { 51 };
            let group = primitive * threads + z;
            let mut rows = vec![[0; 9]; 128 + 6 * width as usize];
            let size = run(&layout, &[input, emit, emit, end], &mut rows);
            assert!(size > 0);
            let mut values = vec![0; size as usize];
            let mut counters = [0, 0, 0];
            let mut stores = Vec::new();
            let mut guest = None;
            for (id, row) in rows[..size as usize].iter().enumerate() {
                let mut a = [0; 4];
                for j in 0..(row[4] & 7) as usize {
                    let value = row[5 + j];
                    a[j] = match row[4] >> (3 + 2 * j) & 3 {
                        0 => value,
                        1 => {
                            assert!((value as usize) < id);
                            assert_eq!(rows[value as usize][3], TEMP);
                            values[value as usize]
                        }
                        _ => panic!("unexpected source"),
                    };
                }
                let result = match (row[1], row[2]) {
                    (LOAD, INPUT) => [x, y, z][a[1] as usize],
                    (LOAD, CB) => match (a[1], a[2]) {
                        (VERTEX_COUNTS, 0) => 51,
                        (GEOMETRY_COUNTS, 0) => 17,
                        (GEOMETRY_COUNTS, 1) => 500,
                        _ => panic!("unexpected count"),
                    },
                    (LOAD, LOCAL) if a[0] == 3 => 700 + a[1],
                    (LOAD, LOCAL) => counters[a[0] as usize],
                    (STORE, LOCAL) => {
                        counters[a[0] as usize] = a[1];
                        continue;
                    }
                    (STORE, SSBO) => {
                        stores.push(a);
                        continue;
                    }
                    (ADD, 0) => a[0] + a[1],
                    (MUL, 0) => a[0] * a[1],
                    _ => panic!("unexpected instruction"),
                };
                if row[3] == ORIGINAL {
                    guest = Some(result);
                }
                values[id] = result;
            }
            assert_eq!(guest, Some(if fixed != 0 { x + 500 } else { primitive }));
            assert_eq!(counters, [0, 2, 3]);
            let mut expected = Vec::new();
            for i in 0..2 {
                let vertex = group * vertices + i;
                expected.push([11, 0, group * index_words + i, vertex]);
                for offset in 0..width {
                    expected.push([12, 0, vertex * width + offset, 700 + offset]);
                }
            }
            expected.push([11, 0, group * index_words + 2, -1]);
            assert_eq!(stores, expected);
        }
    }

    #[test]
    fn capacity_limits_and_preserved_inputs() {
        assert_eq!(size_of::<Layout>(), 17 * 4);
        let mut rows = [[123; 9]; 16];
        let mut layout = Layout {
            geometry: 1,
            threads: 1,
            ..Layout::default()
        };
        let end = [[END_PRIMITIVE, 0, 0, 0, 0, 0, 0, 0]];
        for capacity in 0..14 {
            assert_eq!(run(&layout, &end, &mut rows[1..1 + capacity]), -1);
            assert!(rows[1 + capacity..].iter().all(|row| *row == [123; 9]));
        }
        assert_eq!(run(&layout, &end, &mut rows[1..15]), 14);
        assert_eq!(rows[0], [123; 9]);
        assert_eq!(rows[15], [123; 9]);
        layout.threads = 0;
        assert_eq!(run(&layout, &end, &mut rows), -1);
        let requests =
            [GLOBAL_ID, 26, 27, 28, 29, 30, 31].map(|io| [LOAD, INPUT, io, 0, 0, 0, 0, 0]);
        assert_eq!(run(&layout, &requests, &mut rows), 0);
    }

    #[test]
    fn mixed_requests_keep_source_identity_and_diagnostics() {
        let layout = Layout {
            geometry: 1,
            vertex_buffer: 4,
            vertex_data: 15,
            remap: 13,
            input_words: 144,
            ..Layout::default()
        };
        let requests = [
            [LOAD, INPUT, USER, 0, 0, 0, 1, 70],
            [LOAD, INPUT, 23, 0, 0, 0, 1, 0],
            [LOAD, INPUT, GLOBAL_ID, 0, 0, 0, 0, 0],
            [LOAD, OUTPUT, USER, 0, 0, 0, 1, 22],
            [STORE, OUTPUT, USER, 0, 0, 0, 1, 22],
            [LOAD, OUTPUT, USER, 0, 0, 0, 0, 0],
            [LOAD, INPUT, USER, 0, 0, 0, 0, 0],
        ];
        let mut rows = [[0; 9]; 19];
        assert_eq!(run(&layout, &requests, &mut rows), 19);
        // User attributes take the original primitive vertex from operand
        // two, whereas built-ins take operand one.
        assert_eq!(&rows[1][4..7], &[2 | (2 << 5), 13, 2]);
        assert_eq!(&rows[9][4..7], &[2 | (2 << 5), 13, 1]);
        assert_eq!(&rows[6][1..7], &[ADD, 0, TEMP, 2 | (1 << 3), 5, 70]);
        assert_eq!(&rows[7][5..8], &[4, 0, 6]);
        assert_eq!(&rows[14][5..8], &[4, 0, 13]);
        assert_eq!(rows[15], [3, LOAD, LOCAL, ORIGINAL, 2, 15, 22, 0, 0]);
        assert_eq!(
            rows[16],
            [4, STORE, LOCAL, NONE, 3 | (3 << 7), 15, 22, 0, 0]
        );
        assert_eq!(&rows[17][..3], &[5, 0, OUTPUT]);
        assert_eq!(&rows[18][..3], &[6, 0, INPUT]);
    }
}
