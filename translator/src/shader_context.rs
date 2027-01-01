// SPDX-License-Identifier: MIT
//! Shader metadata, stage linking, passthrough IR, and RT partitioning.
//! Adapted from Ryujinx.Graphics.Shader/Translation/{ShaderDefinitions,
//! TranslatorContext}.cs. Copyright (c) Ryujinx Team and Contributors
//! and Copyright (c) 2026 seedds.

// Pinned Instruction, StorageKind, IoVariable and OutputTopology values.
const ADD: i32 = 2;
const EMIT: i32 = 59;
const END: i32 = 60;
const LOAD: i32 = 79;
const MUL: i32 = 95;
const RETURN: i32 = 102;
const STORE: i32 = 113;
const INPUT: i32 = 1;
const OUTPUT: i32 = 3;
const CBUF: i32 = 5;
const STORAGE: i32 = 6;
const CLIP: i32 = 5;
const INSTANCE_ID: i32 = 16;
const INSTANCE_INDEX: i32 = 17;
const LAYER: i32 = 19;
const POSITION: i32 = 23;
const USER: i32 = 38;
const VERTEX_ID: i32 = 39;
const VERTEX_INDEX: i32 = 40;
const POINT: i32 = 1;
const LINE: i32 = 6;
const TRIANGLE: i32 = 7;
const USER_BASE: i32 = 0x80;

// Geometry passthrough copies the non-adjacent vertices of a primitive.
fn topology(input: i32) -> (i32, i32) {
    match input {
        0 => (POINT, 1),
        1 | 2 => (LINE, 2),
        _ => (TRIANGLE, 3),
    }
}

pub(crate) fn shape([input, passthrough, declared, max, targets]: [i32; 5]) -> [i32; 5] {
    let (output, vertices) = if passthrough != 0 {
        let (output, n) = topology(input);
        // InputVertexCountNoAdjacency defaults to one for an unknown header.
        (output, if (0..=4).contains(&input) { n } else { 1 })
    } else {
        (declared, max)
    };
    let primitive = match output {
        LINE => 2,
        TRIANGLE => 3,
        _ => 1,
    };
    // Every target with any enabled component consumes four registers.
    let targets = targets as u32;
    let pairs = targets | (targets >> 1);
    let colors = ((pairs | (pairs >> 2)) & 0x1111_1111).count_ones() as i32;
    // Store the two counts without their implicit first register/vertex.
    // Zero-initialized compute and synthetic definitions thus work as well.
    [
        output,
        vertices,
        vertices.wrapping_add(vertices / primitive),
        primitive - 1,
        colors * 4,
    ]
}

/// Replace the five constructor inputs with output topology, vertex count,
/// index stride, extra vertices per primitive and registers preceding the mask.
///
/// # Safety
/// The caller supplies an exclusive initialized five-word span.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_context_shape(data: *mut [i32; 5]) {
    if !data.is_null() {
        // SAFETY: The graphics constructor pins exactly five initialized words.
        unsafe {
            *data = shape(*data);
        }
    }
}

// 64 vector widths followed by 64 built-in keys and 32 user vec4 keys.
// Offsets are one-based so a missing key remains zero. The attribute map
// resolves the stage-specific variable and location before this pass.
type Feedback = [i16; 256];
fn feedback(mask: u64, last: bool, words: &[[i32; 2]]) -> Option<Feedback> {
    let (vectors, tail) = words.as_chunks::<4>();
    if !tail.is_empty()
        || vectors.len() > 64
        || (64 - mask.leading_zeros()) as usize > vectors.len()
    {
        return None;
    }
    let mut table = [0; 256];
    for (index, vector) in vectors.iter().enumerate() {
        let mut width = 1;
        for pair in vector.windows(2) {
            let [a, prev] = pair[0];
            let [b, next] = pair[1];
            if a < 0 || b < 0 || prev.wrapping_add(4) != next {
                break;
            }
            width += 1;
        }
        table[index] = width;
        if mask & (1 << index) == 0 {
            continue;
        }
        for (component, &[key, _]) in vector.iter().enumerate() {
            if key < 0 {
                continue;
            }
            let io = key & 255;
            let location = (key >> 8) as usize;
            let slot = if io == USER {
                if location >= 32 {
                    return None;
                }
                let lane = if last && (width == 1 || component >= width as usize) {
                    component
                } else {
                    0
                };
                128 + location * 4 + lane
            } else {
                if io >= 64 || location != 0 {
                    return None;
                }
                64 + io as usize
            };
            // The earliest mapped word wins, including repeated built-ins.
            if table[slot] == 0 {
                table[slot] = (index * 4 + component + 1) as i16;
            }
        }
    }
    Some(table)
}

/// Build the immutable feedback lookup once, before later stage linkage.
///
/// # Safety
/// Input holds `count` initialized pairs and output is a disjoint writable
/// table of 256 i16s. Both spans remain pinned until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_context_feedback(
    mask: u64,
    last: i32,
    words: *const [i32; 2],
    count: i32,
    out: *mut Feedback,
) -> i32 {
    if !(0..=256).contains(&count) || (count != 0 && words.is_null()) || out.is_null() {
        return -1;
    }
    let words = if count == 0 {
        &[]
    } else {
        // SAFETY: The bridge initializes each pair before calling.
        unsafe { std::slice::from_raw_parts(words, count as usize) }
    };
    let Some(table) = feedback(mask, last != 0, words) else {
        return -1;
    };
    // SAFETY: The caller allocated the full fixed-size lookup table.
    unsafe {
        out.write(table);
    }
    0
}

// One quadruple per operation, including the label between shader A and B.
// A store assigns a temporary even if no corresponding B load exists.
fn link(rows: &mut [[i32; 4]], split: usize) -> bool {
    if split >= rows.len() {
        return false;
    }
    let mut written = 0u128;
    for (i, row) in rows.iter_mut().enumerate() {
        let [op, io, location, component] = *row;
        row[0] = if i < split && op == RETURN {
            -2 // branch to B
        } else if io == USER && ((i < split && op == STORE) || (i > split && op == LOAD)) {
            let slot = location.wrapping_mul(4).wrapping_add(component);
            if !(0..128).contains(&slot) {
                return false;
            }
            let bit = 1u128 << slot;
            if i < split {
                written |= bit;
            }
            if written & bit != 0 { slot } else { -1 }
        } else {
            -1
        }; // unchanged
    }
    true
}

/// Return a branch, unchanged operation or user temporary in each first word.
///
/// # Safety
/// The caller pins `count` exclusive initialized four-word rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_context_link(data: *mut [i32; 4], count: i32, split: i32) -> i32 {
    if data.is_null() || count <= 0 || split < 0 {
        return -1;
    }
    // SAFETY: The managed array has exactly four words per operation.
    let rows = unsafe { std::slice::from_raw_parts_mut(data, count as usize) };
    if link(rows, split as usize) { 0 } else { -1 }
}

// Include all helper functions in the single-module threshold, but partition
// only the entries. Each contiguous batch stores its exclusive end index.
// An oversized individual entry stays intact.
pub(crate) fn shards(weights: &mut [i32], entries: usize) -> Option<i32> {
    if entries >= weights.len() {
        return None;
    }
    let total = weights.iter().copied().fold(0i32, i32::wrapping_add);
    weights[0] = i32::from(entries > 16 || total > 250_000);
    let mut first = 1;
    let mut size = 0i32;
    let mut count = 0;
    for index in 1..=entries {
        let ops = weights[index];
        if index > first && size.wrapping_add(ops) > 35_000 {
            count += 1;
            weights[count] = index as i32;
            first = index;
            size = 0;
        }
        size = size.wrapping_add(ops);
    }
    if entries > 0 {
        count += 1;
        weights[count] = (entries + 1) as i32;
    }
    Some(count as i32)
}

/// Plan the driver plus entry shards in a single pass over function weights.
///
/// # Safety
/// The caller pins a mutable array of `count` initialized operation counts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_context_shards(
    weights: *mut i32,
    count: i32,
    entries: i32,
) -> i32 {
    if weights.is_null() || count <= 0 || entries < 0 {
        return -1;
    }
    // SAFETY: The caller owns this array exclusively throughout planning.
    let weights = unsafe { std::slice::from_raw_parts_mut(weights, count as usize) };
    shards(weights, entries as usize).unwrap_or(-1)
}

// Passthrough rows carry instruction, storage, source tags and four words.
// Source tags have arity in bits 0..2, a destination bit at 3, and one bit
// per source from bit 4 to distinguish a prior result from a literal.
type Row = [i32; 7];
#[derive(Clone, Copy)]
enum Arg {
    Literal(i32),
    Value(i32),
}
use Arg::*;

struct Stream<'a> {
    rows: &'a mut [Row],
    used: usize,
}
impl Stream<'_> {
    fn emit(&mut self, inst: i32, storage: i32, args: &[Arg]) -> Arg {
        let id = self.used;
        self.used += 1;
        if let Some(row) = self.rows.get_mut(id) {
            let dest = matches!(inst, LOAD | MUL | ADD);
            *row = [
                inst,
                storage,
                args.len() as i32 | (i32::from(dest) << 3),
                0,
                0,
                0,
                0,
            ];
            for (j, &arg) in args.iter().enumerate() {
                row[j + 3] = match arg {
                    Literal(n) => n,
                    Value(index) => {
                        row[2] |= 16 << j;
                        index
                    }
                };
            }
        }
        Value(id as i32)
    }
    fn store(&mut self, io: i32, location: i32, component: i32, value: Arg) {
        let args = [Literal(io), Literal(location), Literal(component), value];
        match io {
            USER => self.emit(STORE, OUTPUT, &args),
            CLIP | POSITION => self.emit(STORE, OUTPUT, &[args[0], args[2], value]),
            _ => self.emit(STORE, OUTPUT, &[args[0], value]),
        };
    }
    fn geometry(&mut self, vertices: i32, mut mask: u32, layer_written: bool, layer: i32) {
        if layer_written {
            let slot = layer.wrapping_sub(USER_BASE) / 16;
            mask |= 1u32.wrapping_shl(slot as u32);
        }
        for vertex in 0..vertices {
            let mut attrs = mask;
            while attrs != 0 {
                let index = attrs.trailing_zeros() as i32;
                attrs &= attrs - 1;
                for component in 0..4 {
                    let value = self.emit(
                        LOAD,
                        INPUT,
                        &[
                            Literal(USER),
                            Literal(index),
                            Literal(vertex),
                            Literal(component),
                        ],
                    );
                    let output = if USER_BASE + index * 16 + component * 4 == layer {
                        LAYER
                    } else {
                        USER
                    };
                    self.store(output, index, component, value);
                }
            }
            for component in 0..4 {
                let value = self.emit(
                    LOAD,
                    INPUT,
                    &[Literal(POSITION), Literal(vertex), Literal(component)],
                );
                self.store(POSITION, 0, component, value);
            }
            self.emit(EMIT, 0, &[]);
        }
        self.emit(END, 0, &[]);
    }
    fn vertex(&mut self, [instanced, gl, cb, buffer, stride]: [i32; 5], outputs: &[[i32; 4]]) {
        let vertex = self.emit(
            LOAD,
            INPUT,
            &[Literal(if gl != 0 { VERTEX_ID } else { VERTEX_INDEX })],
        );
        let index = if instanced != 0 {
            let count = self.emit(LOAD, CBUF, &[Literal(cb), Literal(0), Literal(0)]);
            let instance = self.emit(
                LOAD,
                INPUT,
                &[Literal(if gl != 0 { INSTANCE_ID } else { INSTANCE_INDEX })],
            );
            let base = self.emit(MUL, 0, &[instance, count]);
            self.emit(ADD, 0, &[base, vertex])
        } else {
            vertex
        };
        let base = self.emit(MUL, 0, &[index, Literal(stride)]);
        for &[io, location, component, offset] in outputs {
            let address = if offset == 0 {
                base
            } else {
                self.emit(ADD, 0, &[base, Literal(offset)])
            };
            let value = self.emit(LOAD, STORAGE, &[Literal(buffer), Literal(0), address]);
            self.store(io, location, component, value);
        }
    }
}

/// Input starts with five parameters followed by vertex output mappings.
/// A geometry request uses [-1, topology, mask, layer-written, layer-offset].
/// On success the first two parameters become output topology and vertex count.
///
/// # Safety
/// The caller pins `words` initialized i32s and `capacity` initialized
/// seven-word rows. Both spans are exclusive and disjoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_context_passthrough(
    data: *mut i32,
    words: i32,
    out: *mut Row,
    capacity: i32,
) -> i32 {
    if data.is_null() || out.is_null() || words < 5 || capacity < 0 {
        return -1;
    }
    // SAFETY: The managed bridge passes both checked array lengths.
    let (data, rows) = unsafe {
        (
            std::slice::from_raw_parts_mut(data, words as usize),
            std::slice::from_raw_parts_mut(out, capacity as usize),
        )
    };
    passthrough(data, rows).map_or(-1, |n| n as i32)
}

/// Emit a vertex reader or a geometry passthrough into caller-owned rows.
pub(crate) fn passthrough(data: &mut [i32], rows: &mut [Row]) -> Option<usize> {
    let (header, rest) = data.split_first_chunk_mut::<5>()?;
    let (outputs, tail) = rest.as_chunks::<4>();
    if !tail.is_empty() {
        return None;
    }
    let mut code = Stream { rows, used: 0 };
    match *header {
        [-1, input, mask, written, layer] if outputs.is_empty() => {
            let (primitive, n) = topology(input);
            code.geometry(n, mask as u32, written != 0, layer);
            header[0] = primitive;
            header[1] = n;
        }
        [0 | 1, ..] => code.vertex(*header, outputs),
        _ => return None,
    }
    (code.used <= code.rows.len()).then_some(code.used)
}

// Resource construction order is observable in descriptor enumeration. Binding
// numbers still come from the exact reservation instance owned by the caller.
const VERTEX_STAGE: i32 = 1;
const GEOMETRY_STAGE: i32 = 4;
#[repr(i32)]
enum Resource {
    Feedback,
    Info,
    Vertex,
    Index,
    Attribute,
    Remap,
    GeometryVertices,
    GeometryIndices,
}

/// Emit at most four feedback slots, vertex info, a vertex buffer, an index
/// texture, and 32 attribute textures. A negative stage disables compute.
///
/// # Safety
/// `out` points to a pinned writable span of 39 pairs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_context_resources(
    stage: i32,
    tfe: i32,
    mut inputs: u32,
    out: *mut [i32; 2],
) -> i32 {
    if out.is_null() {
        return -1;
    }
    let mut count = 0usize;
    let mut append = |resource: Resource, index: i32| {
        // SAFETY: The longest path emits 4 + 2 + 1 + 32 pairs.
        unsafe {
            out.add(count).write([resource as i32, index]);
        }
        count += 1;
    };
    if tfe != 0 {
        for slot in 0..4 {
            append(Resource::Feedback, slot);
        }
    }
    if stage >= 0 {
        append(Resource::Info, 0);
        append(Resource::Vertex, 0);
        match stage {
            VERTEX_STAGE => {
                append(Resource::Index, 0);
                while inputs != 0 {
                    append(Resource::Attribute, inputs.trailing_zeros() as i32);
                    inputs &= inputs - 1;
                }
            }
            GEOMETRY_STAGE => {
                append(Resource::Remap, 0);
                append(Resource::GeometryVertices, 0);
                append(Resource::GeometryIndices, 0);
            }
            _ => {}
        }
    }
    count as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_target_gaps_and_passthrough_headers() {
        for n in 0..512i32 {
            let targets = n.wrapping_mul(0x2718_4245);
            let colors = (0..8).filter(|i| targets >> (4 * i) & 15 != 0).count() as i32;
            let input = n % 6;
            let passthrough = n / 6 % 2;
            let mut spec = [input, passthrough, LINE, n, targets];
            // SAFETY: spec holds five initialized words.
            unsafe {
                feo_ryu_context_shape(&mut spec);
            }
            let (out, vertices) = if passthrough == 0 {
                (LINE, n)
            } else {
                [
                    (POINT, 1),
                    (LINE, 2),
                    (LINE, 2),
                    (TRIANGLE, 3),
                    (TRIANGLE, 3),
                    (TRIANGLE, 1),
                ][input as usize]
            };
            let stride = vertices
                + vertices
                    / if out == LINE {
                        2
                    } else if out == TRIANGLE {
                        3
                    } else {
                        1
                    };
            assert_eq!(
                spec,
                [
                    out,
                    vertices,
                    stride,
                    if out == LINE {
                        1
                    } else if out == TRIANGLE {
                        2
                    } else {
                        0
                    },
                    colors * 4
                ]
            );
        }
        assert_eq!(shape([0, 0, POINT, 3, 0x10f])[4] + 1, 9);
    }

    #[test]
    fn feedback_keeps_first_mapping_and_splits_noncontiguous_lanes() {
        let mut words = [[-1, 0]; 192];
        words[27] = [LAYER, 0];
        words[28] = [LAYER, 24];
        for loc in 0..32 {
            for component in 0..4 {
                let offset = if component == 3 { 32 } else { component * 4 };
                words[32 + loc * 4 + component] = [USER | (loc as i32) << 8, offset as i32];
            }
        }
        for n in 0..512 {
            let loc = n % 32;
            let valid = n / 32;
            let mut data = words;
            for lane in 0..4 {
                if valid & (1 << lane) == 0 {
                    data[32 + loc * 4 + lane][0] = -1;
                }
            }
            let mask = (1 << 6) | (1 << 7) | (1 << (8 + loc));
            let table = feedback(mask, true, &data).unwrap();
            assert_eq!(table[64 + LAYER as usize], 28);
            let width = if valid & 7 == 7 {
                3
            } else if valid & 3 == 3 {
                2
            } else {
                1
            };
            assert_eq!(table[8 + loc], width as i16);
            for lane in 0..4 {
                let expected = if valid & (1 << lane) != 0 && (lane == 0 || lane >= width) {
                    (33 + loc * 4 + lane) as i16
                } else {
                    0
                };
                assert_eq!(table[128 + loc * 4 + lane], expected);
            }
            let early = feedback(mask, false, &data).unwrap();
            assert_eq!(&early[129 + 4 * loc..132 + 4 * loc], &[0; 3]);
        }
        assert!(feedback(1 << 48, true, &words).is_none());
    }

    #[test]
    fn combined_stage_uses_only_written_components() {
        for n in 0..512 {
            let loc = n % 32;
            let lane = (n / 32) % 4;
            let slot = 4 * loc + lane;
            let other = lane ^ (n / 128);
            let mut ops = [
                [STORE, USER, loc, lane],
                [RETURN, 0, 0, 0],
                [STORE, USER, loc, lane],
                [0; 4],
                [LOAD, USER, loc, lane],
                [LOAD, USER, loc, other],
                [LOAD, POSITION, loc, lane],
                [RETURN, 0, 0, 0],
            ];
            // SAFETY: Each operation owns four initialized words.
            assert_eq!(
                unsafe { feo_ryu_context_link(ops.as_mut_ptr(), ops.len() as i32, 3) },
                0
            );
            let expected = if other == lane { slot } else { -1 };
            assert_eq!(
                ops.map(|row| row[0]),
                [slot, -2, slot, -1, slot, expected, -1, -1]
            );
        }
        assert!(!link(&mut [[STORE, USER, 32, 0], [0; 4]], 1));
    }

    #[test]
    fn independent_helper_and_entry_shard_thresholds() {
        let mut limits = [0, 34999, 1, 35001, 0, 4, 179995];
        assert_eq!(shards(&mut limits, 5), Some(3));
        assert_eq!(&limits[..4], &[0, 3, 4, 6]);
        let mut heavy = [0, 8, 249993];
        assert_eq!(shards(&mut heavy, 1), Some(1));
        assert_eq!(&heavy[..2], &[1, 2]);
        for n in 0..512 {
            let entries = n % 37;
            let weights: Vec<i32> = (0..entries + 4)
                .map(|i| ((i * 181 + n * 4211) % 40000) as i32)
                .collect();
            let mut plan = weights.clone();
            let count = shards(&mut plan, entries).unwrap();
            assert_eq!(
                plan[0],
                i32::from(entries > 16 || weights.iter().sum::<i32>() > 250000)
            );
            let mut start = 1;
            for &end in plan.iter().skip(1).take(count as usize) {
                let end = end as usize;
                let size = weights[start..end].iter().sum::<i32>();
                assert!(end > start && (end == start + 1 || size <= 35000));
                if end <= entries {
                    assert!(size + weights[end] > 35000);
                }
                start = end;
            }
            assert_eq!(start, entries + 1);
        }
    }

    fn pass(spec: &mut [i32], dst: &mut [Row]) -> i32 {
        // SAFETY: The request and output slices are disjoint and initialized.
        unsafe {
            feo_ryu_context_passthrough(
                spec.as_mut_ptr(),
                spec.len() as i32,
                dst.as_mut_ptr(),
                dst.len() as i32,
            )
        }
    }

    #[test]
    fn emitted_layer_and_vertex_fetch_order() {
        let mut rows = [[555; 7]; 798];
        for n in 0..512u32 {
            let mask = n.wrapping_mul(0x87654321);
            let slot = n % 32;
            let component = n / 32 % 4;
            let layer = USER_BASE + (16 * slot + 4 * component) as i32;
            let mut header = [-1, (n % 5) as i32, mask as i32, 1, layer];
            let count = pass(&mut header, &mut rows[1..797]);
            let vertices = header[1];
            assert_eq!(
                count,
                vertices * ((mask | 1 << slot).count_ones() as i32 * 8 + 9) + 1
            );
            let generated = &rows[1..=count as usize];
            assert_eq!(generated.last().unwrap()[0], END);
            let mut layers = 0;
            for (i, row) in generated.iter().enumerate() {
                if row[0] == STORE && row[3] == LAYER {
                    let source = &generated[i - 1];
                    assert_eq!(&source[3..], &[USER, slot as i32, layers, component as i32]);
                    assert_eq!(row[4], (i - 1) as i32);
                    layers += 1;
                }
            }
            assert_eq!(layers, vertices);
        }
        assert_eq!(pass(&mut [-1, 4, -1, 0, 0], &mut rows[1..796]), -1);
        assert_eq!(pass(&mut [-1, 4, -1, 0, 0], &mut rows[1..797]), 796);
        assert_eq!(rows[0], [555; 7]);
        assert_eq!(rows[797], [555; 7]);

        let mut data = [1, 1, 7, 2, 44, POSITION, 0, 0, 0, USER, 9, 1, 43];
        assert_eq!(pass(&mut data, &mut rows), 11);
        assert_eq!(rows[0][3], VERTEX_ID);
        assert_eq!(rows[2][3], INSTANCE_ID);
        assert_eq!(rows[6], [LOAD, STORAGE, 75, 2, 0, 5, 0]);
        assert_eq!(rows[10], [STORE, OUTPUT, 132, USER, 9, 1, 9]);
    }

    #[test]
    fn full_vertex_reservations_fit_exactly() {
        let mut rows = [[321; 2]; 41];
        // SAFETY: A 39-row region lies between the sentinels.
        let count = unsafe { feo_ryu_context_resources(1, 1, u32::MAX, rows[1..40].as_mut_ptr()) };
        assert_eq!(count, 39);
        assert_eq!(rows[0], [321; 2]);
        assert_eq!(rows[40], [321; 2]);
        for (index, row) in rows[8..40].iter().enumerate() {
            assert_eq!(*row, [Resource::Attribute as i32, index as i32]);
        }
    }
}
