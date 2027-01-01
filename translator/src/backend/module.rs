// SPDX-License-Identifier: MIT
//! Native SPIR-V 1.3 module writer. Adapted from Spv.Generator/Module.cs and
//! Ryujinx.Graphics.Shader/CodeGen/Spirv/CodeGenContext.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;

const FUNCTION: u32 = 54;
const FUNCTION_END: u32 = 56;
const LABEL: u32 = 248;
const VARIABLE: u32 = 59;
const FUNCTION_STORAGE: u32 = 7;
const ARRAY: i32 = 1 << 10;

// Write sections in their final word format as we visit the IR. In particular
// the (usually much larger) function body needs no per-instruction allocation,
// tags for optional fields, or second decoding pass.
#[derive(Default)]
struct Section {
    words: Vec<u32>,
    invalid: bool,
}

impl Section {
    fn write(&mut self, opcode: u32, prefix: &[u32], args: &[u32]) {
        let count = 1 + prefix.len() + args.len();
        if count > u16::MAX as usize || opcode > u16::MAX.into() {
            self.invalid = true;
            return;
        }
        self.words.reserve(count);
        self.words.push((count as u32) << 16 | opcode);
        self.words.extend_from_slice(prefix);
        self.words.extend_from_slice(args);
    }

    fn string(&mut self, opcode: u32, prefix: &[u32], text: &str) {
        // Include a whole zero word when the UTF-8 byte length is aligned.
        let count = 1 + prefix.len() + text.len() / 4 + 1;
        if count > u16::MAX as usize || text.contains('\0') {
            self.invalid = true;
            return;
        }
        self.words.reserve(count);
        self.words.push((count as u32) << 16 | opcode);
        self.words.extend_from_slice(prefix);
        let (full, tail) = text.as_bytes().as_chunks::<4>();
        self.words
            .extend(full.iter().copied().map(u32::from_le_bytes));
        let mut last = [0; 4];
        last[..tail.len()].copy_from_slice(tail);
        self.words.push(u32::from_le_bytes(last));
    }
}

#[derive(Default)]
pub(super) struct Module {
    pub(super) addressing: u32,
    last_id: u32,
    glsl_id: u32,
    capabilities: Vec<u32>,
    extensions: Section,
    imports: Section,
    entries: Section,
    modes: Section,
    debug: Section,
    annotations: Section,
    declarations: Section,
    functions: Section,
    locals: Section,
    // The first OpLabel of each function and its corresponding segment of
    // Function variables. Late-discovered locals must precede executable code.
    starts: Vec<(usize, usize)>,
    in_function: bool,
    label: u32,
    types: [[u32; 7]; 4],
    interned: HashMap<Box<[u32]>, u32>,
    key: Vec<u32>,
    constants: Vec<u64>,
}

impl Module {
    pub(super) fn id(&mut self) -> u32 {
        self.last_id = self.last_id.saturating_add(1);
        self.last_id
    }

    pub(super) fn cap(&mut self, capability: u32) {
        if !self.capabilities.contains(&capability) {
            self.capabilities.push(capability);
        }
    }

    pub(super) fn extension(&mut self, name: &str) {
        self.extensions.string(10, &[], name);
    }

    pub(super) fn glsl(&mut self) -> u32 {
        if self.glsl_id == 0 {
            self.glsl_id = self.id();
            self.imports.string(11, &[self.glsl_id], "GLSL.std.450");
        }
        self.glsl_id
    }

    pub(super) fn entry(&mut self, model: u32, function: u32, interfaces: &[u32]) {
        self.entries.write(
            15,
            &[model, function, u32::from_le_bytes(*b"main"), 0],
            interfaces,
        );
    }

    pub(super) fn mode(&mut self, function: u32, mode: u32, args: &[u32]) {
        self.modes.write(16, &[function, mode], args);
    }

    pub(super) fn name(&mut self, id: u32, name: &str) {
        self.debug.string(5, &[id], name);
    }

    pub(super) fn member_name(&mut self, id: u32, member: u32, name: &str) {
        self.debug.string(6, &[id, member], name);
    }

    pub(super) fn decorate(&mut self, id: u32, kind: u32, args: &[u32]) {
        self.annotations.write(71, &[id, kind], args);
    }

    pub(super) fn member_decorate(&mut self, id: u32, member: u32, kind: u32, args: &[u32]) {
        self.annotations.write(72, &[id, member, kind], args);
    }

    // Key by opcode, result type (absent for type declarations), and the
    // complete operand list, including literal bits. Only misses allocate.
    // Hash table iteration order never affects the ID or declaration order.
    fn intern(&mut self, op: u32, ty: u32, args: &[u32]) -> u32 {
        self.key.clear();
        self.key.extend([op, ty]);
        self.key.extend_from_slice(args);
        if let Some(&id) = self.interned.get(self.key.as_slice()) {
            return id;
        }
        let id = self.id();
        let prefix = [ty, id];
        self.declarations
            .write(op, &prefix[usize::from(ty == 0)..], args);
        self.interned.insert(self.key.as_slice().into(), id);
        if ty != 0 {
            let word = id as usize / 64;
            self.constants.resize(word + 1, 0);
            self.constants[word] |= 1 << (id & 63);
        }
        id
    }

    pub(super) fn decl(&mut self, op: u32, args: &[u32]) -> u32 {
        self.intern(op, 0, args)
    }

    // Identical structure layouts can need incompatible decorations.
    pub(super) fn unique(&mut self, op: u32, args: &[u32]) -> u32 {
        let id = self.id();
        self.declarations.write(op, &[id], args);
        id
    }

    pub(super) fn ty(&mut self, aggregate: i32) -> u32 {
        if aggregate & ARRAY != 0 {
            let element = self.ty(aggregate & !ARRAY);
            let length = self.constant(U32, 1);
            return self.decl(28, &[element, length]);
        }
        let element = aggregate & 255;
        let extra = aggregate >> 8;
        if !(1..=6).contains(&element) || !(0..=3).contains(&extra) || (element == 1 && extra != 0)
        {
            self.declarations.invalid = true;
            return 0;
        }
        let cached = self.types[extra as usize][element as usize];
        if cached != 0 {
            return cached;
        }
        let id = if extra != 0 {
            let scalar = self.ty(element);
            self.decl(23, &[scalar, 1 + extra as u32])
        } else {
            match element {
                1 => self.decl(19, &[]), // Void
                BOOL => self.decl(20, &[]),
                S32 | U32 => self.decl(21, &[32, u32::from(element == S32)]),
                F32 | F64 => self.decl(22, &[if element == F64 { 64 } else { 32 }]),
                _ => unreachable!(),
            }
        };
        self.types[extra as usize][element as usize] = id;
        id
    }

    pub(super) fn is_constant(&self, id: u32) -> bool {
        self.constants
            .get(id as usize / 64)
            .is_some_and(|bits| bits & (1 << (id & 63)) != 0)
    }

    pub(super) fn literal(&mut self, ty: u32, bits: u32) -> u32 {
        self.intern(43, ty, &[bits])
    }

    pub(super) fn constant64(&mut self, ty: u32, value: u64) -> u32 {
        self.intern(43, ty, &[value as u32, (value >> 32) as u32])
    }

    pub(super) fn null(&mut self, ty: u32) -> u32 {
        self.intern(46, ty, &[])
    }

    pub(super) fn composite(&mut self, ty: u32, parts: &[u32]) -> u32 {
        self.intern(44, ty, parts)
    }

    pub(super) fn constant(&mut self, aggregate: i32, bits: u32) -> u32 {
        let ty = self.ty(aggregate);
        match aggregate {
            BOOL => self.intern(if bits != 0 { 41 } else { 42 }, ty, &[]),
            F64 => self.constant64(ty, f64::from(f32::from_bits(bits)).to_bits()),
            F32 | S32 | U32 => self.literal(ty, bits),
            _ if (V2..ARRAY).contains(&aggregate) && ty != 0 => {
                let element = self.constant(aggregate & 255, bits);
                self.composite(ty, &[element; 4][..1 + (aggregate >> 8) as usize])
            }
            _ => {
                self.declarations.invalid = true;
                0
            }
        }
    }

    pub(super) fn global(&mut self, ptr_ty: u32, storage: u32) -> u32 {
        let id = self.id();
        self.declarations
            .write(VARIABLE, &[ptr_ty, id, storage], &[]);
        id
    }

    pub(super) fn initialized_global(&mut self, ptr_ty: u32, storage: u32, init: u32) -> u32 {
        let id = self.id();
        self.declarations
            .write(VARIABLE, &[ptr_ty, id, storage, init], &[]);
        id
    }

    pub(super) fn variable(&mut self, ptr_ty: u32, init: Option<u32>) -> u32 {
        if self.label == 0 {
            self.locals.invalid = true;
        }
        let id = self.id();
        self.locals
            .write(VARIABLE, &[ptr_ty, id, FUNCTION_STORAGE], init.as_slice());
        id
    }

    pub(super) fn label_id(&self) -> u32 {
        self.label
    }

    pub(super) fn emit(&mut self, op: u32, args: &[u32]) {
        self.functions.write(op, &[], args);
        match op {
            FUNCTION => {
                self.functions.invalid |= self.in_function;
                self.in_function = true;
            }
            LABEL => {
                if self.label == 0 {
                    self.starts
                        .push((self.functions.words.len(), self.locals.words.len()));
                }
                self.label = args.first().copied().unwrap_or(0);
                self.functions.invalid |= !self.in_function || self.label == 0;
            }
            FUNCTION_END => {
                self.functions.invalid |= !self.in_function;
                self.in_function = false;
                self.label = 0;
            }
            _ => {}
        }
    }

    pub(super) fn result(&mut self, op: u32, ty: u32, args: &[u32]) -> u32 {
        let id = self.id();
        self.functions.write(op, &[ty, id], args);
        if op == FUNCTION {
            self.functions.invalid |= self.in_function;
            self.in_function = true;
        }
        id
    }

    pub(super) fn finish(self) -> Result<Vec<u32>> {
        let sections = [
            self.extensions,
            self.imports,
            self.entries,
            self.modes,
            self.debug,
            self.annotations,
            self.declarations,
        ];
        ensure!(!self.in_function, "unterminated SPIR-V function");
        ensure!(
            !self.functions.invalid && !self.locals.invalid && !sections.iter().any(|s| s.invalid),
            "invalid SPIR-V instruction or declaration"
        );
        ensure!(self.last_id < u32::MAX, "SPIR-V ID overflow");
        let bound = self.last_id + 1;
        let mut words = Vec::new();
        words.try_reserve_exact(
            8 + self.capabilities.len() * 2
                + sections.iter().map(|s| s.words.len()).sum::<usize>()
                + self.functions.words.len()
                + self.locals.words.len(),
        )?;
        words.extend([0x0723_0203, 0x0001_0300, 0, bound, 0]);
        for capability in self.capabilities {
            words.extend([0x2_0011, capability]);
        }
        for (index, section) in sections.into_iter().enumerate() {
            if index == 2 {
                words.extend([0x3_000e, self.addressing, 1]); // MemoryModel GLSL450
            }
            words.extend_from_slice(&section.words);
        }
        // Merge the locals and body streams in one linear pass, without
        // shifting a long function each time another local becomes live.
        let mut body = 0;
        let mut local = 0;
        for (end, next) in self.starts {
            words.extend_from_slice(&self.locals.words[local..next]);
            words.extend_from_slice(&self.functions.words[body..end]);
            body = end;
            local = next;
        }
        words.extend_from_slice(&self.locals.words[local..]);
        words.extend_from_slice(&self.functions.words[body..]);
        Ok(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instructions(mut words: &[u32]) -> Vec<(u32, &[u32])> {
        let mut result = Vec::new();
        while let Some(&header) = words.first() {
            let len = (header >> 16) as usize;
            result.push((header & 65535, &words[1..len]));
            words = &words[len..];
        }
        result
    }

    #[test]
    fn late_variables_are_scoped_to_the_first_label_of_each_function() {
        for n in 0..256 {
            let mut m = Module::default();
            let void = m.ty(1);
            let sig = m.decl(33, &[void]);
            let word = m.ty(U32);
            let ptr = m.decl(32, &[FUNCTION_STORAGE, word]);
            let value = m.constant(U32, 0x8000_0000 + n);
            let mut body = vec![];
            for i in 0..=n % 9 {
                let func = if i == 0 {
                    let id = m.id();
                    m.emit(FUNCTION, &[void, id, 0, sig]);
                    m.entry(5, id, &[]);
                    m.mode(id, 17, &[1 + n % 32, 1 + n / 32, 1]);
                    id
                } else {
                    m.result(FUNCTION, void, &[0, sig])
                };
                let start = m.id();
                m.emit(LABEL, &[start]);
                let end = m.id();
                m.emit(249, &[end]);
                m.emit(LABEL, &[end]);
                assert_eq!(m.label_id(), end);
                body.extend([0x5_0036, void, func, 0, sig, 0x2_00f8, start]);
                let mut tail = vec![0x2_00f9, end, 0x2_00f8, end];
                for j in 0..(n + i) % 7 {
                    let init = (j % 2 == 1).then_some(value);
                    let var = m.variable(ptr, init);
                    body.extend([
                        if init.is_some() { 0x5_003b } else { 0x4_003b },
                        ptr,
                        var,
                        7,
                    ]);
                    body.extend(init);
                    m.emit(62, &[var, value]);
                    let read = m.result(61, word, &[var]);
                    tail.extend([0x3_003e, var, value, 0x4_003d, word, read, var]);
                }
                m.emit(253, &[]);
                m.emit(FUNCTION_END, &[]);
                assert_eq!(m.label_id(), 0);
                body.extend(tail);
                body.extend([0x1_00fd, 0x1_0038]);
            }
            m.cap(1);
            let bound = m.last_id + 1;
            let words = m.finish().unwrap();
            assert_eq!(&words[..5], &[0x0723_0203, 0x0001_0300, 0, bound, 0]);
            assert_eq!(&words[words.len() - body.len()..], body);
            let ops = instructions(&words[5..]);
            assert_eq!(ops[0], (17, [1].as_slice()));
            assert_eq!(ops[1], (14, [0, 1].as_slice()));
            assert_eq!(ops[2], (15, [5, 6, 0x6e69_616d, 0].as_slice()));
            assert_eq!(ops[3], (16, [6, 17, 1 + n % 32, 1 + n / 32, 1].as_slice()));
        }
    }

    #[test]
    fn interned_types_and_constants_preserve_bits_and_distinguish_ids() {
        let mut m = Module::default();
        let mut constants = vec![];
        for n in 0..512u32 {
            let bits = n.wrapping_mul(0x9e37_79b9);
            let fp = m.constant(F32, bits);
            let fp_type = m.ty(F32);
            assert_eq!(fp, m.literal(fp_type, bits));
            assert_ne!(fp, m.constant(S32, bits));
            assert_ne!(fp, m.constant(U32, bits));
            let wide = m.constant(F64, bits);
            let wide_type = m.ty(F64);
            assert_eq!(
                wide,
                m.constant64(wide_type, f64::from(f32::from_bits(bits)).to_bits())
            );
            let flag = m.constant(BOOL, n);
            assert_eq!(flag, m.constant(BOOL, u32::from(n != 0)));
            let size = n as usize % 3;
            let kind = [V2, V3, V4][size] | F32;
            let vector = m.ty(kind);
            assert_eq!(vector, m.decl(23, &[fp_type, 2 + size as u32]));
            let copy = m.composite(vector, &[fp; 4][..size + 2]);
            assert_eq!(copy, m.constant(kind, bits));
            let null = m.null(vector);
            assert_ne!(null, copy);
            assert!(!m.is_constant(vector));
            constants.extend([fp, wide, flag, copy, null]);
        }
        assert!(constants.into_iter().all(|id| m.is_constant(id)));
        assert!(!m.is_constant(0));
        assert!(!m.is_constant(u32::MAX));
        let words = m.finish().unwrap();
        let ops = instructions(&words[5..]);
        assert_eq!(ops.iter().filter(|(op, _)| *op == 43).count(), 512 * 4);
        assert_eq!(ops.iter().filter(|(op, _)| *op == 44).count(), 512);
        assert_eq!(ops.iter().filter(|(op, _)| *op == 46).count(), 3);
    }

    #[test]
    fn debug_text_is_padded_and_sections_are_emitted_in_logical_order() {
        for n in 0..256 {
            let name = format!("position_{}π", "v".repeat(n));
            let mut m = Module::default();
            let ty = m.ty(U32);
            let block = m.unique(30, &[ty]);
            assert_ne!(block, m.decl(30, &[ty]));
            m.member_decorate(block, 0, 35, &[0]);
            m.decorate(block, 2, &[]);
            m.member_name(block, 0, &name);
            let uniform = m.decl(32, &[2, block]);
            let buffer = m.global(uniform, 2);
            m.name(buffer, "cbuf");
            let private = m.decl(32, &[6, ty]);
            let init = m.constant(U32, n as u32);
            let var = m.initialized_global(private, 6, init);
            let import = m.glsl();
            assert_eq!(import, m.glsl());
            m.extension("SPV_KHR_storage_buffer_storage_class");
            m.cap(1);
            let words = m.finish().unwrap();
            let ops = instructions(&words[5..]);
            assert_eq!(
                ops.iter().take(8).map(|x| x.0).collect::<Vec<_>>(),
                [17, 10, 11, 14, 6, 5, 72, 71]
            );
            assert_eq!(ops[2].1[0], import);
            assert_eq!(ops[4].1[..2], [block, 0]);
            let bytes: Vec<_> = ops[4].1[2..]
                .iter()
                .copied()
                .flat_map(u32::to_le_bytes)
                .collect();
            assert_eq!(bytes.len(), 4 * (name.len() / 4 + 1));
            assert_eq!(&bytes[..name.len()], name.as_bytes());
            assert!(bytes[name.len()..].iter().all(|&b| b == 0));
            assert_eq!(ops[5].1, [buffer, u32::from_le_bytes(*b"cbuf"), 0]);
            assert!(ops.contains(&(VARIABLE, [private, var, 6, init].as_slice())));
        }
    }

    #[test]
    fn malformed_instructions_and_embedded_terminators_are_rejected() {
        let mut m = Module::default();
        m.name(1, "abc\0def");
        assert!(m.finish().is_err());
        let mut m = Module::default();
        m.emit(65_536, &[]);
        assert!(m.finish().is_err());
        let mut m = Module::default();
        m.emit(251, &vec![1; 65_535]);
        assert!(m.finish().is_err());
        let mut m = Module::default();
        m.variable(1, None);
        assert!(m.finish().is_err());
        let mut m = Module::default();
        m.result(FUNCTION, 1, &[0, 2]);
        assert!(m.finish().is_err());
    }
}
