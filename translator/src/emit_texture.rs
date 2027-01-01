// SPDX-License-Identifier: MIT
//! Maxwell and Ampere texture operand scheduling and surface lowering.
//! Ampere scratch operands follow Instructions/InstEmitAmpereMem.cs.
//! Adapted from Ryujinx.Graphics.Shader Instructions/InstEmit{Texture,Surface}.cs.
//! Copyright (c) Ryujinx Team and Contributors.

// Pinned SamplerType and TextureFlags values.
const BUFFER: i32 = 2;
const D2: i32 = 3;
const D3: i32 = 4;
const CUBE: i32 = 5;
const ARRAY: i32 = 1 << 8;
const MULTISAMPLE: i32 = 1 << 9;
const SHADOW: i32 = 1 << 10;

const BINDLESS: i32 = 1;
const GATHER: i32 = 2;
const DERIVATIVES: i32 = 4;
const INTEGER: i32 = 8;
const BIAS: i32 = 16;
const LEVEL: i32 = 32;
const OFFSET: i32 = 64;
const OFFSETS: i32 = 128;
const COHERENT: i32 = 256;
const ROW_WRAP: i32 = 512;
const RZ: i32 = 255;

// InstTable rows. TXA and SYNC belong to other emitters.
const TEX: u32 = 261;
const TEX_B: u32 = 262;
const TEXS: u32 = 263;
const TEXS_HALF: u32 = 264;
const TLD: u32 = 265;
const TLD_B: u32 = 266;
const TLDS: u32 = 267;
const TLDS_HALF: u32 = 268;
const TLD4: u32 = 269;
const TLD4_B: u32 = 270;
const TLD4S: u32 = 271;
const TLD4S_HALF: u32 = 272;
const TMML: u32 = 273;
const TMML_B: u32 = 274;
const TXD: u32 = 276;
const TXD_B: u32 = 277;
const TXQ: u32 = 278;
const TXQ_B: u32 = 279;

// Texture plan header: action, sampler, flags, handle, mask/query, argument
// count, instruction count, destination count. A single-word record
// means discard or log an invalid compact target. A bad query still needs
// its source reads. Destinations use 8 register bits, a local flag, then
// a signed query component. Optional post-writes use a 16-bit source index
// above the register, discard and half-packing bits.
// Pinned IntermediateRepresentation/Instruction.cs.
const SAMPLE: i32 = 116;
const LOD: i32 = 80;
const SIZE: i32 = 118;
const SAMPLES: i32 = 117;
const BAD_QUERY: i32 = -3;
const LOCAL: i32 = 256;
const PACK: i32 = 512;
const HEADER: usize = 8;

#[derive(Clone, Copy)]
struct Bits(u64);

impl Bits {
    fn get(self, pos: u32, width: u32) -> i32 {
        ((self.0 >> pos) & ((1 << width) - 1)) as i32
    }

    fn bit(self, pos: u32) -> bool {
        self.0 & (1 << pos) != 0
    }
}

// A source command packs operation, argument slot, and a 16-bit payload.
// Copy registers in issue order even when the resulting operands are used
// out of order, more than once, or discarded. Copies at RZ differ from
// literal zeroes after the register range.
const COPY: i32 = 0;
const CONSTANT: i32 = 1;
const HOLD: i32 = 2;
const EXTRACT: i32 = 4;
const MASK16: i32 = 6;
const UNIFORM_HANDLE: i32 = 7;
const METADATA: i32 = 8;
const PROBE: i32 = 9;
const RECORD: i32 = 10;
const ZERO: i32 = 0xffff;

fn register(index: i32) -> i32 {
    if index > RZ { ZERO } else { index }
}

// A descriptor probe is conditional on the sampler still being 'from'.
// A successful transition drops the trailing dummy argument(s).
fn probe(from: i32, to: i32, drop: i32) -> i32 {
    (PROBE << 24) | (from << 16) | (drop << 8) | to
}

struct Sources<'a> {
    out: &'a mut Vec<i32>,
    start: usize,
    a: i32,
    b: i32,
    count: i32,
}

impl<'a> Sources<'a> {
    fn new(op: Bits, out: &'a mut Vec<i32>) -> Self {
        let start = out.len();
        out.extend([0; HEADER]);
        Self {
            out,
            start,
            a: op.get(8, 8),
            b: op.get(20, 8),
            count: 0,
        }
    }

    fn put(&mut self, action: i32, value: i32) {
        self.out.push((action << 24) | (self.count << 16) | value);
        self.count += 1;
    }

    fn zero(&mut self) {
        self.put(CONSTANT, 0);
    }

    fn read_a(&mut self) {
        self.put(COPY, register(self.a));
        self.a += 1;
    }

    fn read_b(&mut self) {
        self.put(COPY, register(self.b));
        self.b += 1;
    }

    fn defer(&mut self, from_a: bool) -> usize {
        let reg = if from_a { &mut self.a } else { &mut self.b };
        let index = self.out.len();
        // Slot 255 means read without attaching it to the texture.
        self.out.push((255 << 16) | register(*reg));
        *reg += 1;
        index
    }

    fn attach(&mut self, index: usize) {
        self.out[index] = (self.out[index] & 0xffff) | (self.count << 16);
        self.count += 1;
    }

    fn hold(&mut self, from_a: bool, bank: i32) {
        let reg = if from_a { &mut self.a } else { &mut self.b };
        self.out.push(((HOLD + bank) << 24) | register(*reg));
        *reg += 1;
    }

    fn extract(&mut self, bank: i32, bit: i32, width: i32) {
        self.put(EXTRACT + bank, (width << 8) | bit);
    }

    fn header(&mut self, action: i32, ty: i32, flags: i32, handle: i32, mask: i32) {
        if flags & ROW_WRAP != 0 {
            self.out.push(RECORD << 24);
        }
        let commands = self.out.len() - self.start - HEADER;
        self.out[self.start..self.start + HEADER].copy_from_slice(&[
            action,
            ty,
            flags,
            handle,
            mask,
            self.count,
            commands as i32,
            0,
        ]);
    }

    fn outputs(&mut self, action: i32, mask: i32, mut dest: i32) {
        for component in 0..4 {
            if mask & (1 << component) == 0 || dest >= RZ {
                continue;
            }
            let channel = match action {
                SAMPLE => Some(0),
                LOD if component < 2 => Some(component ^ 1),
                LOD => Some(-2), // unsupported, emit comment before the zero
                SIZE => Some(component),
                SAMPLES if component == 2 => Some(0),
                _ => None,
            };
            if let Some(channel) = channel {
                self.out.push(dest | (channel << 9));
                self.out[self.start + 7] += 1;
            }
            dest += 1;
        }
    }
}

fn texture(row: u32, op: Bits, out: &mut Vec<i32>) {
    let dest = op.get(0, 8);
    if dest == RZ {
        out.push(0);
        return;
    }
    let bindless = matches!(row, TEX_B | TLD_B | TLD4_B | TMML_B | TXD_B | TXQ_B);
    let mut flags = if bindless { BINDLESS } else { 0 };
    let handle = if bindless { 0 } else { op.get(36, 13) };
    let mask = op.get(31, 4);
    let mut src = Sources::new(op, out);
    if matches!(row, TXQ | TXQ_B) {
        if bindless {
            src.read_a();
        }
        src.read_a();
        let query = op.get(22, 6);
        let action = match query {
            1 => SIZE,
            2 => SAMPLES,
            _ => BAD_QUERY,
        };
        let ty = if query == 2 {
            D2 | MULTISAMPLE
        } else if mask & 4 != 0 {
            D3
        } else {
            D2
        };
        if !bindless {
            src.out.push(METADATA << 24);
        }
        src.header(action, ty, flags, handle, query);
        src.outputs(action, mask, dest);
        return;
    }

    let dim = op.get(29, 2);
    let array = op.bit(28);
    let coords = [1, 2, 3, 3][dim as usize];
    let mut ty = [D2, D2, D3, CUBE][dim as usize] | if array { ARRAY } else { 0 };
    let fetch = matches!(row, TLD | TLD_B);
    let gather = matches!(row, TLD4 | TLD4_B);
    let grad = matches!(row, TXD | TXD_B);
    let lod_query = matches!(row, TMML | TMML_B);
    let ms = fetch && op.bit(50);
    let depth = !fetch && !lod_query && !grad && op.bit(50);
    let offset = match row {
        TEX => op.get(54, 1),
        TEX_B => op.get(36, 1),
        TLD4 => op.get(54, 2),
        TLD4_B => op.get(36, 2),
        TMML | TMML_B => 0,
        _ => op.get(35, 1),
    };
    let lod = match row {
        TEX => op.get(55, 3),
        TEX_B => op.get(37, 3),
        TLD | TLD_B => {
            if op.bit(55) {
                3
            } else {
                1
            }
        }
        _ => 0,
    };
    if fetch {
        flags |= INTEGER;
        if dim == 0 && !array && !ms && lod == 1 && offset == 0 {
            if bindless {
                ty = BUFFER;
            } else {
                // The live descriptor chooses a buffer or a 16384-wide
                // texture. RowWrap marks this deferred decision.
                flags |= ROW_WRAP;
                src.out.push(probe(D2, BUFFER, 2));
            }
        }
    }

    if bindless && lod_query {
        src.read_b();
    }
    let layer = (array && !grad).then(|| src.defer(true));
    if bindless && !lod_query {
        if grad {
            src.read_a();
        } else {
            src.read_b();
        }
    }
    for _ in 0..coords {
        src.read_a();
    }
    let pad = dim == 0 && ty != BUFFER;
    if pad {
        src.zero();
    }
    if let Some(layer) = layer {
        src.attach(layer);
    }

    if lod_query {
        src.header(LOD, ty, flags, handle, mask);
        src.outputs(LOD, mask, dest);
        return;
    }

    if grad {
        flags |= DERIVATIVES;
        src.hold(true, 0);
        if array {
            src.put(MASK16, 0);
        }
        for _ in 0..2 * coords {
            src.read_b();
            if pad {
                src.zero();
            }
        }
    }
    let level = (lod > 1).then(|| src.defer(false));
    if matches!(offset, 1 | 2) && !grad {
        src.hold(false, 0);
        if offset == 2 {
            src.hold(false, 1);
        }
    }
    if depth {
        src.read_b();
        ty |= SHADOW;
    }
    if matches!(lod, 1 | 3 | 7) && !ms && ty != BUFFER {
        if let Some(i) = level {
            src.attach(i);
        } else {
            src.zero();
        }
        flags |= LEVEL;
    }
    if matches!(offset, 1 | 2) {
        let texels = if offset == 2 { 4 } else { 1 };
        for i in 0..coords * texels {
            if gather {
                src.extract((i >> 2) & 1, (i & 3) * 8, 6);
            } else {
                src.extract(0, i * 4 + if grad { 16 } else { 0 }, 4);
            }
        }
        if pad {
            for _ in 0..texels {
                src.zero();
            }
        }
        flags |= if offset == 2 { OFFSETS } else { OFFSET };
    }
    if gather {
        flags |= GATHER;
        if !depth {
            src.put(CONSTANT, op.get(if bindless { 38 } else { 56 }, 2));
        }
    }
    if matches!(lod, 2 | 6)
        && let Some(i) = level
    {
        src.attach(i);
        flags |= BIAS;
    }
    if ms {
        src.read_b();
        ty |= MULTISAMPLE;
    }
    src.header(SAMPLE, ty, flags, handle, mask);
    src.outputs(SAMPLE, mask, dest);
}

fn compact(row: u32, op: Bits, out: &mut Vec<i32>) {
    let rd = [op.get(0, 8), op.get(28, 8)];
    if rd == [RZ, RZ] {
        out.push(0);
        return;
    }
    let target = op.get(53, 4);
    let gather = matches!(row, TLD4S | TLD4S_HALF);
    let fetch = matches!(row, TLDS | TLDS_HALF);
    let (mut ty, mut flags) = if gather {
        (D2, GATHER)
    } else if fetch {
        let ty = match target {
            0 | 1 | 2 | 4 | 5 | 12 => D2,
            6 => D2 | MULTISAMPLE,
            7 => D3,
            8 => D2 | ARRAY,
            _ => {
                out.push(-2);
                return;
            }
        };
        (ty, INTEGER | LEVEL)
    } else {
        let ty = match target {
            0..=3 => D2,
            4..=6 => D2 | SHADOW,
            7 | 8 => D2 | ARRAY,
            9 => D2 | ARRAY | SHADOW,
            10 | 11 => D3,
            12 | 13 => CUBE,
            _ => {
                out.push(-1);
                return;
            }
        };
        (
            ty,
            if matches!(target, 1 | 4 | 7 | 10 | 12) {
                0
            } else {
                LEVEL
            },
        )
    };

    let mut src = Sources::new(op, out);
    if gather {
        let offset = op.bit(51);
        let depth = op.bit(50);
        src.read_a();
        if offset || depth {
            src.read_a();
        } else {
            src.read_b();
        }
        // The compare register is read *after* offsets but inserted before
        // them in the source list.
        let compare = src.count;
        if depth {
            src.count += 1;
        }
        if offset {
            src.hold(false, 0);
            src.extract(0, 0, 6);
            src.extract(0, 8, 6);
            flags |= OFFSET;
        }
        if depth {
            src.out.push((compare << 16) | register(src.b));
            ty |= SHADOW;
        } else {
            src.put(CONSTANT, op.get(52, 2));
        }
    } else if fetch {
        match target {
            0 | 1 => {
                if target == 0 {
                    src.out.push(probe(D2, BUFFER, 2));
                }
                src.read_a();
                src.zero();
                if target == 0 {
                    flags |= ROW_WRAP;
                    src.zero();
                } else {
                    src.read_b();
                }
            }
            2 => {
                src.read_a();
                src.read_b();
                src.zero();
            }
            8 => {
                src.read_b();
                src.read_b();
                src.read_a();
                src.zero();
            }
            _ => {
                src.read_a();
                src.read_a();
                if target != 4 {
                    src.read_b();
                }
                if matches!(target, 4 | 7) {
                    src.zero();
                }
            }
        }
        if matches!(target, 4 | 12) {
            src.hold(false, 0);
            src.extract(0, 0, 4);
            src.extract(0, 4, 4);
            flags |= OFFSET;
        }
    } else if ty & ARRAY != 0 {
        let layer = src.defer(true);
        src.read_a();
        src.read_b();
        src.attach(layer);
        if ty & SHADOW != 0 {
            src.read_b();
        }
        if flags & LEVEL != 0 {
            src.zero();
        }
    } else {
        src.read_a();
        if target == 0 {
            src.zero();
        } else {
            if !matches!(target, 1 | 2) {
                src.read_a();
            }
            src.read_b();
            if matches!(target, 5 | 13) {
                src.read_b();
            }
        }
        if matches!(target, 0 | 2 | 6 | 11) {
            src.zero();
        }
    }
    let select = if gather { 4 } else { op.get(50, 3) as usize };
    let mask: i32 = if rd[1] == RZ {
        [1, 2, 4, 8, 3, 9, 10, 12][select]
    } else {
        [7, 11, 13, 14, 15, 0, 0, 0][select]
    };
    let half = matches!(row, TEXS_HALF | TLDS_HALF | TLD4S_HALF);
    src.header(SAMPLE, ty, flags, op.get(36, 13), mask);
    let n = mask.count_ones() as i32;
    src.out[src.start + 7] = n;
    if half {
        src.out.extend(std::iter::repeat_n(LOCAL, n as usize));
        // Both writes are emitted, even if a pair has no source lanes.
        src.out.extend([PACK | rd[0], PACK | rd[1] | (2 << 16)]);
    } else {
        for i in 0..n {
            src.out.push((rd[i as usize / 2] + (i & 1)).min(RZ));
        }
    }
}

/// Lower Ampere's logical sources into the same ordered instructions as
/// Maxwell. Keep the existing 4-word handle prefix and early form failures.
/// At most 11 physical reads (TXD), 18 source selectors (cube array
/// gather with four offsets), 4 query channels and 4 writes follow the
/// 11-word header. The temporary fits in a fixed stack buffer.
pub(crate) fn ampere_texture(start: usize, words: &mut Vec<i32>) {
    let raw = &words[start..];
    if raw[0] < 0 {
        return;
    }
    let mut scratch = [0; 11 + 11 + 18 + 4 + 4];
    let p = &mut scratch[..raw.len()];
    p.copy_from_slice(raw);
    words.truncate(start + 4);
    let inst = match p[0] {
        0 => SAMPLE,
        1 => LOD,
        2 => SIZE,
        3 => SAMPLES,
        _ => BAD_QUERY,
    };
    let mut ty = p[4];
    let flags = p[5];
    let mut src = Sources::new(Bits(0), words);
    if p[0] >= 2 {
        if flags & BINDLESS == 0 {
            src.out.push(METADATA << 24);
        } else {
            ty = D2;
        }
    }

    // Reserve each physical read in issue order. The selectors below attach
    // a destination slot or turn that read into a packed offset source.
    let base = src.out.len();
    let selectors = 11 + p[7] as usize;
    for &reg in &p[11..selectors] {
        let reg = if reg == RZ { ZERO } else { reg };
        src.out.push((255 << 16) | reg);
    }
    if flags & ROW_WRAP != 0 {
        // Ampere queries after reading the registers. The two successful
        // probes remove Y padding then the explicit zero level.
        src.out.extend([probe(D2, 1, 1), probe(1, BUFFER, 1)]);
    }
    let mut first_packed = None;
    let end = selectors + p[8] as usize;
    for &selector in &p[selectors..end] {
        if selector == -5 {
            src.put(UNIFORM_HANDLE, 0);
        } else if selector < 0 {
            src.put(CONSTANT, !selector);
        } else {
            let index = base + (selector & 255) as usize;
            let width = selector >> 16;
            if width == 0 {
                src.attach(index);
            } else {
                let bank = i32::from(*first_packed.get_or_insert(index) != index);
                src.out[index] = ((HOLD + bank) << 24) | (src.out[index] & 0xffff);
                if width == 1 {
                    src.put(MASK16, 0);
                } else {
                    src.extract(bank, (selector >> 8) & 255, width);
                }
            }
        }
    }
    let mask = if inst == BAD_QUERY { p[0] - 2 } else { p[6] };
    src.header(inst, ty, flags, 0, mask);
    src.out[src.start + 7] = p[9];
    let writes = p.len() - p[10] as usize;
    if inst == SAMPLE {
        src.out.extend(std::iter::repeat_n(LOCAL, p[9] as usize));
    } else {
        for &channel in &p[end..writes] {
            src.out.push(LOCAL | (channel << 9));
        }
    }
    for (i, &dest) in p[writes..].iter().enumerate() {
        let index = i as i32;
        if dest < 0 {
            // Pack before discarding a write beyond RZ.
            let target = if !dest >= RZ { LOCAL } else { !dest };
            src.out.push(PACK | target | (index << 17));
        } else if dest < RZ {
            src.out.push(dest | (index << 16));
        }
    }
}

// Surface loads and stores, atomics and reductions share one layout with
// Ampere. Resolve metadata, Metal enablement and RT callbacks at emission.
const LOAD: i32 = 75;
const STORE: i32 = 76;
const ATOMIC: i32 = 77;
const REDUCE: i32 = -1;
const DISCARD_RESULT: i32 = 1 << 22;
const PREDICATE_RESULT: i32 = 1 << 24;

struct Surface {
    kind: i32,
    dim: i32,
    size: i32,
    channels: Option<i32>,
    op: i32,
    clamp: i32,
    cas: bool,
    predicate: bool,
    byte_address: bool,
    coherent: bool,
    dest: i32,
    coord: i32,
    value: i32,
    handle_reg: i32,
    handle: i32,
}

impl Surface {
    fn append(&self, out: &mut Vec<i32>) {
        // Pad only 1D textures (including arrays). Buffer reads remain scalar.
        let (ty, coords) = match self.dim {
            0 => (D2, 0x102),
            1 => (BUFFER, 1),
            2 => (D2 | ARRAY, 0x103),
            3 => (D2, 2),
            4 => (D2 | ARRAY, 3),
            5 => (D3, 3),
            _ => (0, 0),
        };
        let mut flags = if self.handle_reg >= 0 { BINDLESS } else { 0 };
        let mut mask = 0;
        let mut extend = 0;
        let mut metal = 0;
        let (format, shift, count) = if matches!(self.kind, ATOMIC | REDUCE) {
            let op = if self.cas {
                9
            } else if self.op <= 8 {
                self.op
            } else {
                0
            };
            flags |= (op << 16) | (self.clamp << 20);
            if self.kind == REDUCE || (self.dest == RZ && !self.cas && !self.predicate) {
                flags |= DISCARD_RESULT;
            }
            if self.predicate {
                flags |= PREDICATE_RESULT;
            }

            // Metal allows U64 min/max only on these dimensions, with a
            // discarded result. Preserve the original non-Metal path too.
            metal = match self.size {
                0 | 1 | 6 => 0,
                2 if self.kind == ATOMIC => {
                    if flags & DISCARD_RESULT != 0
                        && matches!(op, 1 | 2)
                        && matches!(self.dim, 3..=5)
                    {
                        3 // read both words
                    } else {
                        2 // unsupported U64 form
                    }
                }
                _ => 1, // unsupported source width
            };
            // Descriptor-sized formats carry the negated fallback format
            // for handles in a non-default uniform buffer.
            let format = [11, 12, 23, 10, 17, 23, -12, -11][self.size as usize];
            let shift = if matches!(self.size, 2 | 5 | 7) { 3 } else { 2 };
            (format, shift, 1 + i32::from(self.cas))
        } else {
            if self.coherent {
                flags |= COHERENT;
            }
            if let Some(channels) = self.channels {
                mask = channels;
                (-1, 0, channels.count_ones() as i32)
            } else {
                let size = self.size as usize;
                let count = [1, 1, 1, 1, 1, 2, 4, 4][size];
                mask = (1 << count) - 1;
                // Positive values are zero-extension masks. Negative
                // values specify the width for signed extraction.
                extend = [0xff, -8, 0xffff, -16, 0, 0, 0, 0][size];
                let shift = [0, 0, 1, 1, 2, 3, 4, 4][size];
                let format = [3, 4, 8, 9, 11, 23, 35, 35][size];
                (format, shift, count)
            }
        };
        let count = if self.kind == LOAD {
            count.min(RZ - self.dest)
        } else {
            count
        };
        // The source stream interleaves reads with descriptor queries (-1)
        // and byte-address conversion (-2 - shift). Atomic source reads
        // follow the descriptor, whereas formatted stores read data first.
        let x = i32::from(self.handle_reg >= 0);
        let lanes = coords & 255;
        let input = if self.kind == LOAD { 0 } else { count };
        let atomic = matches!(self.kind, ATOMIC | REDUCE);
        let rt = self.channels.is_some() && matches!(mask, 1 | 3 | 15);
        out.extend([
            if atomic { ATOMIC } else { self.kind },
            ty,
            flags,
            format,
            mask,
            if self.kind == REDUCE { -1 } else { self.dest },
            x + lanes + input,
            i32::from(rt),
            x,
            count,
            extend,
            metal,
            self.dim | (self.op << 8),
            self.handle,
        ]);
        if self.handle_reg >= 0 {
            out.push(self.handle_reg);
        }
        let mut coord = self.coord;
        for i in 0..lanes {
            if i == 1 && coords & 256 != 0 {
                out.push(ZERO);
            } else {
                out.push(register(coord));
                coord += 1;
            }
        }
        if self.byte_address {
            out.push(-2 - shift);
        }
        if atomic {
            out.push(-1);
        }
        for i in 0..input + i32::from(metal == 3) {
            out.push(register(self.value + i));
        }
        if !atomic {
            out.push(-1);
        }
    }
}

fn maxwell_surface(row: u32, op: Bits, out: &mut Vec<i32>) {
    let kind = match row {
        245..=249 => ATOMIC,
        250..=253 => LOAD,
        254..=255 => REDUCE,
        _ => STORE,
    };
    let bindless = matches!(row, 245 | 247 | 248 | 250 | 252 | 254 | 256 | 258);
    let channels = matches!(row, 252 | 253 | 258 | 259);
    let cas = matches!(row, 248 | 249);
    let size_pos = if kind != ATOMIC {
        20
    } else if bindless {
        36
    } else {
        51
    };
    Surface {
        kind,
        dim: op.get(33, 3),
        size: op.get(size_pos, 3),
        channels: channels.then(|| op.get(20, 4)),
        op: match kind {
            ATOMIC if !cas => op.get(29, 4),
            REDUCE => op.get(24, 3),
            _ => 0,
        },
        clamp: op.get(49, 2),
        cas,
        predicate: row == 247 && op.get(51, 3) != 7,
        byte_address: !channels && op.bit(if kind == ATOMIC { 28 } else { 23 }),
        coherent: op.get(24, 2) == 1,
        dest: op.get(0, 8),
        coord: op.get(8, 8),
        value: op.get(if kind == ATOMIC { 20 } else { 0 }, 8),
        handle_reg: if bindless { op.get(39, 8) } else { -1 },
        handle: if bindless { 0 } else { op.get(36, 13) },
    }
    .append(out);
}

/// Append the surface source stream after Ampere's form checks and
/// handle plan. The emitter supplies the remapped handle and cbuf slot.
pub(crate) fn ampere_surface(lo: u64, hi: u64, words: &mut Vec<i32>) {
    let lo = Bits(lo);
    let hi = Bits(hi);
    let opcode = lo.get(0, 12);
    let size = hi.get(9, 3);
    let reduction = matches!(opcode, 0x59f | 0x3a0);
    let kind = match opcode {
        0xb97 | 0xb99 | 0x998 | 0x99a | 0xf97 => LOAD,
        0xb9b | 0xb9d | 0x99c | 0x99e | 0xf9b => STORE,
        0x59f | 0x3a0 if size != 2 => REDUCE,
        0x59f | 0x3a0 | 0x593 | 0x394 | 0x595 | 0x396 => ATOMIC,
        _ => return,
    };
    let channels = matches!(opcode, 0xb97 | 0xb9b | 0x998 | 0x99c | 0xf97 | 0xf9b);
    let cas = matches!(opcode, 0x595 | 0x396);
    Surface {
        kind,
        dim: lo.get(61, 3),
        size,
        channels: channels.then(|| hi.get(8, 4)),
        op: if cas {
            0
        } else {
            hi.get(23, if reduction { 3 } else { 4 })
        },
        clamp: 0,
        cas,
        predicate: false,
        byte_address: false,
        coherent: false,
        dest: if reduction { RZ } else { lo.get(16, 8) },
        coord: lo.get(24, 8),
        value: lo.get(32, 8),
        handle_reg: match opcode {
            0xf97 | 0xf9b => 256 + lo.get(40, 6),
            0x394 | 0x396 | 0x3a0 | 0x998 | 0x99a | 0x99c | 0x99e => hi.get(0, 8),
            _ => -1,
        },
        handle: 0,
    }
    .append(words);
}

/// Append one Maxwell plan. No resources are touched until the managed
/// emitter actually runs, after control-flow and predicate handling.
pub(crate) fn plan(row: u32, lo: u64, _hi: u64, words: &mut Vec<i32>) {
    match row {
        245..=259 => maxwell_surface(row, Bits(lo), words),
        TEXS | TEXS_HALF | TLDS | TLDS_HALF | TLD4S | TLD4S_HALF => compact(row, Bits(lo), words),
        TEX | TEX_B | TLD | TLD_B | TLD4 | TLD4_B | TMML | TMML_B | TXD | TXD_B | TXQ | TXQ_B => {
            texture(row, Bits(lo), words)
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn maxwell(row: u32, lo: u64) -> Vec<i32> {
        let mut words = Vec::new();
        plan(row, lo, 0, &mut words);
        words
    }

    #[test]
    fn query_masks_advance_past_omitted_channels_and_stop_at_rz() {
        for dest in [0, 1, 252, 253, 254, 255] {
            for mask in 0..16 {
                for (row, query) in [(TXQ, 1), (TXQ_B, 2), (TMML, 0)] {
                    let p = maxwell(row, dest | mask << 31 | query << 22);
                    if dest == 255 {
                        assert_eq!(p, [0]);
                        continue;
                    }
                    let mut outputs = Vec::new();
                    let channels = (0..4).filter(|i| mask & (1 << i) != 0);
                    for (rd, channel) in (dest..255).zip(channels) {
                        match query {
                            0 => outputs.push(
                                rd as i32 | ((if channel < 2 { channel ^ 1 } else { -2 }) << 9),
                            ),
                            1 => outputs.push(rd as i32 | (channel << 9)),
                            2 if channel == 2 => outputs.push(rd as i32),
                            _ => {}
                        }
                    }
                    assert_eq!(p[7] as usize, outputs.len());
                    assert_eq!(&p[HEADER + p[6] as usize..], outputs);
                }
            }
        }
    }

    #[test]
    fn linear_fetch_defers_only_the_bound_descriptor() {
        let lo = (12 << 8) | (42 << 20) | (1 << 31);
        assert_eq!(
            maxwell(TLD_B, lo),
            [
                SAMPLE,
                BUFFER,
                BINDLESS | INTEGER,
                0,
                1,
                2,
                2,
                1,
                42,
                0x1000c,
                0
            ]
        );
        assert_eq!(
            maxwell(TLD, lo),
            [
                SAMPLE,
                D2,
                INTEGER | LEVEL | ROW_WRAP,
                0,
                1,
                3,
                5,
                1,
                probe(D2, BUFFER, 2),
                12,
                0x1010000,
                0x1020000,
                RECORD << 24,
                0
            ]
        );
    }

    #[test]
    fn compact_gather_reads_comparison_last_but_places_it_before_offsets() {
        let lo = 7 | (11 << 8) | (20 << 20) | (15 << 28) | (3 << 50);
        let p = maxwell(TLD4S_HALF, lo);
        assert_eq!(
            &p[..HEADER],
            [SAMPLE, D2 | SHADOW, GATHER | OFFSET, 0, 15, 5, 6, 4]
        );
        assert_eq!(
            &p[HEADER..],
            [
                11,
                (1 << 16) | 12,
                (HOLD << 24) | 20,
                (EXTRACT << 24) | (3 << 16) | 0x600,
                (EXTRACT << 24) | (4 << 16) | 0x608,
                (2 << 16) | 21,
                LOCAL,
                LOCAL,
                LOCAL,
                LOCAL,
                PACK | 7,
                PACK | (2 << 16) | 15
            ]
        );
    }

    #[test]
    fn metal_u64_checks_dimension_operation_and_discarded_result() {
        for dim in 0..8 {
            for op in 0..16 {
                for rd in [0, 254, 255] {
                    let lo = rd | op << 29 | dim << 33 | 2 << 51;
                    let allowed = rd == 255 && (op == 1 || op == 2) && (3..=5).contains(&dim);
                    let p = maxwell(246, lo);
                    assert_eq!(p[11], if allowed { 3 } else { 2 });
                    assert_eq!(p[2] & DISCARD_RESULT != 0, rd == 255);
                    assert_eq!(p[12], (dim | op << 8) as i32);
                }
            }
        }
    }

    #[test]
    fn binary_load_masks_and_truncation() {
        for size in 0..8 {
            let p = maxwell(251, 253 | size << 20 | 1 << 23 | 1 << 24);
            assert_eq!(p[2], COHERENT);
            assert_eq!(p[4], [1, 1, 1, 1, 1, 3, 15, 15][size as usize]);
            assert_eq!(-2 - p[16], [0, 0, 1, 1, 2, 3, 4, 4][size as usize]);
            assert_eq!(p[9], if size <= 4 { 1 } else { 2 });
            assert_eq!(p[10], [255, -8, 65535, -16, 0, 0, 0, 0][size as usize]);
        }
    }

    #[test]
    fn ampere_uniform_handle_and_wide_reduction() {
        let mut p = vec![77];
        ampere_surface(0, 0, &mut p);
        assert_eq!(p, [77]);
        ampere_surface(0xf97 | 253 << 16 | 63 << 40 | 4 << 61, 15 << 8, &mut p);
        assert_eq!(
            &p[..],
            [
                77,
                LOAD,
                D2 | ARRAY,
                BINDLESS,
                -1,
                15,
                253,
                4,
                1,
                1,
                2,
                0,
                0,
                4,
                0,
                319,
                0,
                1,
                2,
                -1
            ]
        );
        p.clear();
        ampere_surface(0x3a0 | 3 << 61, 41 | 2 << 9 | 1 << 23, &mut p);
        assert_eq!(p[0], ATOMIC);
        assert_eq!(p[2], BINDLESS | DISCARD_RESULT | (1 << 16));
        assert_eq!((p[5], p[14], p[11]), (RZ, 41, 3));
    }

    #[test]
    fn ampere_descriptor_probes_follow_reads_and_preserve_early_failures() {
        let mut p = vec![
            42,
            0,
            -1,
            2,
            12,
            D2,
            INTEGER | LEVEL | ROW_WRAP,
            15,
            1,
            3,
            4,
            2,
            4,
            0,
            -1,
            -1,
            !254,
            !255,
        ];
        ampere_texture(1, &mut p);
        assert_eq!(&p[..5], [42, 0, -1, 2, 12]);
        let t = &p[5..];
        assert_eq!(
            &t[..8],
            [SAMPLE, D2, INTEGER | LEVEL | ROW_WRAP, 0, 15, 3, 6, 4]
        );
        assert_eq!(
            &t[8..14],
            [
                4,
                probe(D2, 1, 1),
                probe(1, BUFFER, 1),
                (CONSTANT << 24) | (1 << 16),
                (CONSTANT << 24) | (2 << 16),
                RECORD << 24
            ]
        );
        assert_eq!(
            &t[14..],
            [
                LOCAL,
                LOCAL,
                LOCAL,
                LOCAL,
                PACK | 254,
                PACK | LOCAL | (2 << 16)
            ]
        );
        for error in -6..=-1 {
            let mut p = vec![88, error, 63, 1];
            let saved = p.clone();
            ampere_texture(1, &mut p);
            assert_eq!(p, saved);
        }
    }

    #[test]
    fn ampere_unbound_queries_read_urz_then_zero_and_use_local_channels() {
        let mut p = vec![
            3, 63, -1, 0, CUBE, BINDLESS, 5, 1, 2, 2, 2, RZ, -5, 0, -1, 0, 254, 255,
        ];
        ampere_texture(0, &mut p);
        let t = &p[4..];
        assert_eq!(&t[..8], [SAMPLES, D2, BINDLESS, 0, 5, 2, 2, 2]);
        assert_eq!(
            &t[8..],
            [
                (1 << 16) | ZERO,
                UNIFORM_HANDLE << 24,
                LOCAL | (-1 << 9),
                LOCAL,
                254
            ]
        );
    }

    #[test]
    fn surface_store_resolves_the_descriptor_after_all_data_reads() {
        // 1D array store: GPR handle, X, Y padding, array index, shift,
        // then four data reads including RZ and the literal zero beyond it.
        let p = maxwell(
            256,
            253 | (254 << 8) | (6 << 20) | (1 << 23) | (2 << 33) | (39 << 39),
        );
        assert_eq!(p[6], 8);
        assert_eq!(&p[14..], [39, 254, ZERO, 255, -6, 253, 254, 255, ZERO, -1]);
        let p = maxwell(246, 1 | (4 << 8) | (8 << 20) | (1 << 28) | (3 << 33));
        assert_eq!(&p[14..], [4, 5, -4, -1, 8]);
    }

    #[test]
    fn every_source_is_initialized_once_and_plans_append_without_overlap() {
        let mut seed = 0xca51_35d2_3919_aa5e_u64;
        let mut p = Vec::with_capacity(64);
        for row in 244..=280 {
            for _ in 0..256 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                p.clear();
                p.push(-987);
                plan(row, seed, 0, &mut p);
                assert_eq!(p[0], -987);
                let p = &p[1..];
                match row {
                    244 | 260 | 275 | 280 => assert!(p.is_empty()),
                    245..=259 => {
                        let sources = &p[14..];
                        assert_eq!(sources.iter().filter(|&&r| r == -1).count(), 1);
                        assert_eq!(
                            sources.iter().filter(|&&r| r >= 0).count(),
                            p[6] as usize + usize::from(p[11] == 3)
                        );
                    }
                    _ if p[0] <= 0 && p[0] != BAD_QUERY => assert_eq!(p.len(), 1),
                    _ => {
                        let end = HEADER + p[6] as usize;
                        assert!(matches!(p.len() - end - p[7] as usize, 0 | 2));
                        let mut held = [false; 2];
                        let mut slots = 0u32;
                        for cmd in &p[HEADER..end] {
                            let action = cmd >> 24;
                            let slot = (cmd >> 16) & 255;
                            match action {
                                METADATA | PROBE | RECORD => continue,
                                COPY if slot == 255 => continue,
                                2 | 3 => {
                                    held[(action - HOLD) as usize] = true;
                                    continue;
                                }
                                4 | 5 => assert!(held[(action - EXTRACT) as usize]),
                                MASK16 => assert!(held[0]),
                                COPY | CONSTANT => {}
                                _ => panic!("unexpected source command"),
                            }
                            assert_eq!(slots & (1 << slot), 0);
                            slots |= 1 << slot;
                        }
                        assert_eq!(slots, (1 << p[5]) - 1);
                    }
                }
            }
        }
    }
}
