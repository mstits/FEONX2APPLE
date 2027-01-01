// SPDX-License-Identifier: MIT
//! Maxwell scalar and paired floating-point lowering, adapted from
//! Ryujinx.Graphics.Shader/Instructions/InstEmitFloat{Arithmetic,MinMax}.cs,
//! InstEmitAluHelper.cs and Decoders/InstDecoders.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.
//!
//! Build a short straight-line program for each emission. Slots A/B/C
//! hold source operands and OUT the result. Slots 4..7 hold either the
//! corresponding upper half lanes or scalar temporaries. Rust chooses
//! the instruction sequence. The managed side owns the actual operands.

const A: u32 = 0;
const B: u32 = 1;
const C: u32 = 2;
const OUT: u32 = 3;
const HIGH: u32 = 4;
const RZ: u32 = 255;
const PT: u32 = 7;

// Low eight bits of the pinned Instruction enum. The extra bit selects
// the FP32/FP64 bank specified in the program header.
const FP: u32 = 256;
const ABS: u32 = FP | 1;
const ADD: u32 = FP | 2;
const AND: u32 = 20;
const OR: u32 = 23;
const EQ: u32 = 32;
const SELECT: u32 = 42;
const FMA: u32 = FP | 68;
const MAX: u32 = FP | 89;
const MIN: u32 = FP | 92;
const MUL: u32 = FP | 95;
const NEG: u32 = FP | 98;
const PACK_HALF: u32 = 100;
const SHL: u32 = 104;

// Keep in sync with FloatStep in ryu_emit_float and ryu_compare_more.
// Most steps take one word. Only unaligned literals need a payload word.
// The three double-source steps each materialize a pair with one word.
#[repr(u32)]
#[derive(Clone, Copy)]
enum Step {
    Register,
    Immediate,
    Bank,
    Predicate,
    Move,
    Low,
    High,
    Unary,
    Binary,
    Ternary,
    Saturate,
    Flush,
    ZeroFactor,
    RoundedAdd,
    RoundedMul,
    RoundedFma,
    Deferred,
    InvalidScale,
    HalfAdd,
    HalfMul,
    HalfFma,
    RegisterPair,
    ImmediatePair,
    BankPair,
    AlignedConstant,
    InvertedPredicate,
}

struct Program<'a>(&'a mut Vec<i32>);

impl Program<'_> {
    fn header(&mut self, rd: u32, wide: bool, write_cc: bool, bank_high: u32) {
        let flags = u32::from(wide) << 8 | u32::from(write_cc) << 9;
        self.0.push((rd | flags | bank_high << 10) as i32);
    }

    fn step(&mut self, command: Step, dst: u32, arg: u32) {
        self.0.push((command as u32 | dst << 8 | arg << 11) as i32);
    }

    fn constant(&mut self, dst: u32, bits: u32) {
        // The high 21 bits fit beside the step and destination. This
        // covers all Imm20 floats, widened half literals and scale factors.
        if bits & 0x7ff == 0 {
            self.step(Step::AlignedConstant, dst, bits >> 11);
        } else {
            self.step(Step::Immediate, dst, 0);
            self.0.push(bits as i32);
        }
    }

    fn source(&mut self, dst: u32, src: Source) {
        match src {
            Source::Register(r) => self.step(Step::Register, dst, r),
            Source::Immediate(bits) => self.constant(dst, bits),
            Source::Bank(addr) => self.step(Step::Bank, dst, addr),
        }
    }

    fn scalar_source(&mut self, dst: u32, src: Source, wide: bool) {
        if !wide {
            self.source(dst, src);
            return;
        }
        // Register pairs use an odd upper register (which can alias the
        // lower register). The split FP64 immediate supplies the 20 high
        // bits, leaving the low word and twelve mantissa bits zero.
        match src {
            Source::Register(r) => self.step(Step::RegisterPair, dst, r | (r | 1) << 8),
            Source::Immediate(bits) => self.step(Step::ImmediatePair, dst, bits >> 12),
            Source::Bank(addr) => self.step(Step::BankPair, dst, addr),
        }
    }

    // A general IR operation stores its opcode followed by up to three
    // 3-bit input slots. The result may overwrite one of the inputs.
    fn unary(&mut self, dst: u32, inst: u32, x: u32) {
        self.step(Step::Unary, dst, inst | x << 9);
    }

    fn binary(&mut self, dst: u32, inst: u32, x: u32, y: u32) {
        self.step(Step::Binary, dst, inst | x << 9 | y << 12);
    }

    fn ternary(&mut self, dst: u32, inst: u32, x: u32, y: u32, z: u32) {
        self.step(Step::Ternary, dst, inst | x << 9 | y << 12 | z << 15);
    }

    fn modify(&mut self, dst: u32, mods: Modifiers) {
        if mods.abs {
            self.unary(dst, ABS, dst);
        }
        if mods.neg {
            self.unary(dst, NEG, dst);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Register(u32),
    Immediate(u32),
    Bank(u32), // 5-bit bank followed by 14-bit word offset
}

impl Source {
    fn normalized(self) -> Self {
        match self {
            Self::Register(RZ) => Self::Immediate(0),
            other => other,
        }
    }

    fn constant(self) -> bool {
        matches!(self.normalized(), Self::Immediate(_))
    }
}

#[derive(Clone, Copy, Default)]
struct Modifiers {
    abs: bool,
    neg: bool,
}

impl Modifiers {
    fn neg(neg: bool) -> Self {
        Self { abs: false, neg }
    }

    fn half_flags(self, swizzle: u32) -> u32 {
        swizzle | u32::from(self.abs) << 2 | u32::from(self.neg) << 3
    }

    fn can_be_neg_zero(self, src: Source) -> bool {
        match src.normalized() {
            Source::Immediate(bits) => {
                let magnitude = bits & 0x7fff_ffff;
                let sign = !self.abs && bits >> 31 != 0;
                magnitude == 0 && sign != self.neg
            }
            _ => !self.abs || self.neg,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Math {
    Add,
    Fma,
    MinMax,
    Mul,
}

#[derive(Clone, Copy, PartialEq)]
enum Form {
    Register,
    Short,
    Bank,
    RegBank,
    Full,
}

#[derive(Clone, Copy)]
struct Op {
    raw: u64,
    math: Math,
    form: Form,
}

impl Op {
    fn bits(self, start: u32, mask: u32) -> u32 {
        (self.raw >> start) as u32 & mask
    }

    fn bit(self, start: u32) -> bool {
        self.bits(start, 1) != 0
    }

    fn rd(self) -> u32 {
        self.bits(0, 255)
    }

    fn source_a(self) -> Source {
        Source::Register(self.bits(8, 255))
    }

    fn source_b(self, half: bool) -> Source {
        match self.form {
            Form::Register => Source::Register(self.bits(20, 255)),
            Form::RegBank => Source::Register(self.bits(39, 255)),
            Form::Bank => Source::Bank(self.bits(20, 0x7ffff)),
            Form::Full => Source::Immediate((self.raw >> 20) as u32),
            Form::Short => {
                // The 20th bit is split off into instruction bit 56.
                let imm = self.bits(20, 0x7ffff) | self.bits(56, 1) << 19;
                Source::Immediate(if half {
                    ((imm & 1023) << 6) | ((imm >> 10) << 22)
                } else {
                    imm << 12
                })
            }
        }
    }

    fn source_c(self) -> Source {
        match self.form {
            Form::RegBank => Source::Bank(self.bits(20, 0x7ffff)),
            Form::Full => Source::Register(self.rd()),
            _ => Source::Register(self.bits(39, 255)),
        }
    }

    fn scalar(self, p: &mut Program<'_>, wide: bool) {
        let full = self.form == Form::Full;
        // There is at most one cbuf input, in B or C. Keep its high word
        // offset in the header so 0x3fff + 1 cannot carry into the bank.
        let bank_high = if wide && matches!(self.form, Form::Bank | Form::RegBank) {
            self.bits(20, 0x3fff) + 1
        } else {
            0
        };
        p.header(
            self.rd(),
            wide,
            self.bit(if full { 52 } else { 47 }),
            bank_high,
        );
        let a = self.source_a();
        let b = self.source_b(false);
        p.scalar_source(A, a, wide);
        p.scalar_source(B, b, wide);
        let predicate = self.bits(39, 15);
        if self.math == Math::Fma {
            p.scalar_source(C, self.source_c(), wide);
        } else if self.math == Math::MinMax {
            let load = if predicate & 8 == 0 {
                Step::Predicate
            } else {
                Step::InvertedPredicate
            };
            p.step(load, C, predicate & 7);
        }

        let shift = if full { 8 } else { 0 };
        if matches!(self.math, Math::Add | Math::MinMax) {
            let ma = Modifiers {
                abs: self.bit(46 + shift),
                neg: self.bit(48 + shift),
            };
            let mb = Modifiers {
                abs: self.bit(49 + shift),
                neg: self.bit(45 + shift),
            };
            p.modify(A, ma);
            p.modify(B, mb);
            if self.math == Math::MinMax {
                if wide {
                    p.binary(4, MIN, A, B);
                    p.binary(5, MAX, A, B);
                    p.ternary(OUT, SELECT, C, 4, 5);
                } else {
                    minmax(p, predicate, a, b, ma, mb);
                }
                return;
            }
        } else {
            // The product sign is applied to B, including for DFMA/DMUL.
            if self.math == Math::Fma || !full {
                p.modify(B, Modifiers::neg(self.bit(48 + shift)));
            }
            if self.math == Math::Fma {
                p.modify(C, Modifiers::neg(self.bit(49 + shift)));
            }
        }

        // Double and 32-bit-immediate encodings always use nearest here.
        let round = if wide || full {
            0
        } else {
            self.bits(if self.math == Math::Fma { 51 } else { 39 }, 3)
        };
        let mode = if wide {
            0
        } else if self.math == Math::Add {
            self.bits(44, 1)
        } else if self.math == Math::Fma || full {
            self.bits(53, 3)
        } else {
            self.bits(44, 3)
        };
        let ftz = round != 0 && matches!(mode, 1 | 2);
        let fmz = mode == 2;
        let scale = if self.math == Math::Mul && !wide && !full {
            self.bits(41, 7)
        } else {
            0
        };
        if self.math == Math::Mul && round == 3 && scale == 0 {
            // The SSA pass must see the original factors when deciding
            // whether this product is an interpolation divide.
            p.binary(OUT, MUL, A, B);
            p.step(
                Step::Deferred,
                OUT,
                1 | u32::from(ftz) << 1 | u32::from(fmz) << 2,
            );
        } else {
            if ftz {
                p.step(Step::Flush, A, 0);
                p.step(Step::Flush, B, 0);
                if self.math == Math::Fma {
                    p.step(Step::Flush, C, 0);
                }
            }
            match self.math {
                Math::Add if round == 0 => p.binary(OUT, ADD, A, B),
                Math::Add => p.step(Step::RoundedAdd, OUT, round),
                Math::Fma => {
                    if round == 0 {
                        p.ternary(OUT, FMA, A, B, C);
                    } else {
                        p.step(Step::RoundedFma, OUT, round);
                    }
                    if fmz {
                        p.step(Step::ZeroFactor, 5, 0);
                        p.ternary(OUT, SELECT, 5, C, OUT);
                    }
                }
                Math::Mul => multiply(p, round, scale, fmz),
                Math::MinMax => return,
            }
            if ftz {
                p.step(Step::Flush, OUT, 0);
            }
        }
        let sat = match self.form {
            Form::Full => self.math != Math::Add && self.bit(55),
            _ => !wide && self.bit(50),
        };
        if sat {
            p.step(Step::Saturate, OUT, 0);
        }
    }
}

fn multiply(p: &mut Program<'_>, round: u32, scale: u32, fmz: bool) {
    // FMZ tests the unscaled factors. Slot 4 holds the optional scale,
    // which the directed helper applies without overflowing intermediates.
    if fmz {
        p.step(Step::ZeroFactor, 5, 0);
    }
    if scale != 0 {
        let factor: f32 = match scale {
            1 => 0.5,
            2 => 0.25,
            3 => 0.125,
            4 => 8.,
            5 => 4.,
            6 => 2.,
            _ => {
                p.step(Step::InvalidScale, 0, scale);
                1.
            }
        };
        p.constant(4, factor.to_bits());
        if round == 0 {
            p.binary(A, MUL, A, 4);
        }
    }
    if round == 0 {
        p.binary(OUT, MUL, A, B);
    } else {
        p.step(Step::RoundedMul, OUT, round);
    }
    if fmz {
        p.constant(4, 0);
        p.ternary(OUT, SELECT, 5, 4, OUT);
    }
}

// The two sources here are registers, literals or cbuf words with at
// most an absolute and a negate each. Resolve the shared FPMinMax proof
// directly on that restricted input domain before allocating IR.
fn minmax(p: &mut Program<'_>, predicate: u32, a: Source, b: Source, ma: Modifiers, mb: Modifiers) {
    let pick = (predicate & 7 == PT).then_some(predicate & 8 == 0);
    if a.normalized() == b.normalized() && ma.abs == mb.abs {
        if ma.neg == mb.neg {
            p.step(Step::Move, OUT, A);
            return;
        }
        p.unary(OUT, ABS, if ma.neg { B } else { A });
        match pick {
            Some(true) => p.unary(OUT, NEG, OUT),
            Some(false) => {}
            None => {
                p.unary(4, NEG, OUT);
                p.ternary(OUT, SELECT, C, 4, OUT);
            }
        }
        return;
    }
    let nonzero = |src: Source| matches!(src.normalized(), Source::Immediate(bits) if bits & 0x7fff_ffff != 0);
    let tie = !nonzero(a) && !nonzero(b) && (ma.can_be_neg_zero(a) || mb.can_be_neg_zero(b));
    if tie {
        // A signed-zero tie uses OR for min, AND for max.
        p.binary(4, OR, A, B);
        p.constant(5, 1);
        p.binary(5, SHL, 4, 5);
        p.constant(6, 0);
        p.binary(5, EQ, 5, 6);
    }
    if pick != Some(false) {
        p.binary(OUT, MIN, A, B);
        if tie {
            p.ternary(OUT, SELECT, 5, 4, OUT);
        }
    }
    if pick != Some(true) {
        let dst = if pick.is_some() { OUT } else { 7 };
        if tie {
            p.binary(6, AND, A, B);
        }
        p.binary(dst, MAX, A, B);
        if tie {
            p.ternary(dst, SELECT, 5, 6, dst);
        }
    }
    if pick.is_none() {
        p.ternary(OUT, SELECT, C, OUT, 7);
    }
}

#[derive(Clone, Copy)]
struct HalfSrc {
    src: Source,
    swizzle: u32,
    mods: Modifiers,
}

impl HalfSrc {
    fn new(src: Source, swizzle: u32, mods: Modifiers) -> Self {
        Self { src, swizzle, mods }
    }

    fn unpack(self, p: &mut Program<'_>, slot: u32) {
        match self.src {
            Source::Immediate(bits) => {
                p.constant(slot, crate::folding::half(bits as u16) as u32);
                p.constant(
                    slot + HIGH,
                    crate::folding::half((bits >> 16) as u16) as u32,
                );
            }
            src if self.swizzle == 1 => {
                p.source(slot, src);
                p.step(Step::Move, slot + HIGH, slot);
            }
            src => {
                // The source is shared but each lane has its own unpack,
                // including the replicated H0H0 and H1H1 swizzles.
                p.source(OUT, src);
                let low = if self.swizzle == 3 {
                    Step::High
                } else {
                    Step::Low
                };
                let high = if self.swizzle == 2 {
                    Step::Low
                } else {
                    Step::High
                };
                p.step(low, slot, OUT);
                p.step(high, slot + HIGH, OUT);
            }
        }
        p.modify(slot, self.mods);
        p.modify(slot + HIGH, self.mods);
    }
}

impl Op {
    fn half_sources(self) -> [HalfSrc; 3] {
        use Form::*;
        let full = self.form == Full;
        let sw_a = if full && self.math != Math::Fma {
            self.bits(53, 3)
        } else {
            self.bits(47, 3)
        };
        let sw_b = match self.form {
            Register => self.bits(28, 3),
            Bank => 1,
            RegBank => self.bits(53, 3),
            Short | Full => 0,
        };
        let sw_c = match self.form {
            Register => self.bits(35, 3),
            Short | Bank => self.bits(53, 3),
            RegBank => 1,
            Full => 0,
        };
        let mut ma = Modifiers::default();
        let mut mb = Modifiers::default();
        let mut mc = Modifiers::default();
        if self.math == Math::Fma {
            mb.neg = match self.form {
                Register => self.bit(31),
                Bank | RegBank => self.bit(56),
                Short | Full => false,
            };
            mc.neg = self.bit(if self.form == Register { 30 } else { 51 });
        } else {
            ma.abs = !full && self.bit(44);
            // HMUL2.I places the product sign on A, unlike its R and C
            // encodings. Only HADD2.32I supports a full-immediate negate.
            ma.neg = if self.math == Math::Add {
                self.bit(if full { 56 } else { 43 })
            } else {
                self.form == Short && self.bit(43)
            };
            match self.form {
                Register => {
                    mb.abs = self.bit(30);
                    mb.neg = self.bit(31);
                }
                Bank => {
                    mb.abs = self.bit(54);
                    mb.neg = self.bit(if self.math == Math::Add { 56 } else { 43 });
                }
                _ => {}
            }
        }
        [
            HalfSrc::new(self.source_a(), sw_a, ma),
            HalfSrc::new(self.source_b(true), sw_b, mb),
            HalfSrc::new(self.source_c(), sw_c, mc),
        ]
    }

    fn half(self, p: &mut Program<'_>) {
        p.header(self.rd(), false, false, 0);
        let sources = self.half_sources();
        let sources = &sources[..if self.math == Math::Fma { 3 } else { 2 }];
        let format = if self.form == Form::Full {
            0
        } else {
            self.bits(49, 3)
        };
        let sat = match self.form {
            Form::Register => self.bit(32),
            Form::Full if self.math == Math::Fma => false,
            _ => self.bit(52),
        };
        if format == 0
            && sources.iter().all(|s| s.swizzle != 1)
            && sources.iter().any(|s| !s.src.constant())
        {
            let mut flags = u32::from(sat) << 12;
            for (i, s) in sources.iter().enumerate() {
                p.source(i as u32, s.src);
                flags |= s.mods.half_flags(s.swizzle) << (4 * i);
            }
            let cmd = match self.math {
                Math::Add => Step::HalfAdd,
                Math::Mul => Step::HalfMul,
                Math::Fma => Step::HalfFma,
                Math::MinMax => return,
            };
            p.step(cmd, OUT, flags);
            return;
        }

        for (i, s) in sources.iter().enumerate() {
            s.unpack(p, i as u32);
        }
        for lane in [0, HIGH] {
            let dst = OUT + lane;
            match self.math {
                Math::Add => p.binary(dst, ADD, A + lane, B + lane),
                Math::Mul => p.binary(dst, MUL, A + lane, B + lane),
                Math::Fma => p.ternary(dst, FMA, A + lane, B + lane, C + lane),
                Math::MinMax => return,
            }
            if sat {
                p.step(Step::Saturate, dst, 0);
            }
        }
        // F32 still computes both lanes but writes only the first.
        // Merge formats preserve the other half of the old destination.
        if format == 1 {
            return;
        }
        if format >= 2 {
            p.source(A, Source::Register(self.rd()));
            if format == 2 {
                p.step(Step::High, OUT + HIGH, A);
            } else {
                p.step(Step::Low, OUT, A);
            }
        }
        p.binary(OUT, PACK_HALF, OUT, OUT + HIGH);
    }
}

/// Append a plan for one Maxwell arithmetic row. Other rows belong to
/// sibling planners in the same function-wide batch.
pub(crate) fn plan(row: u32, lo: u64, _hi: u64, words: &mut Vec<i32>) {
    use Math::*;
    // The pinned table orders each family as R, I, C, [Rc], [32i].
    let (math, start) = match row {
        30..=32 => (Add, 30),
        34..=37 => (Fma, 34),
        38..=40 => (MinMax, 38),
        41..=43 => (Mul, 41),
        57..=60 => (Add, 57),
        68..=72 => (Fma, 68),
        76..=78 => (MinMax, 76),
        79..=82 => (Mul, 79),
        92..=95 => (Add, 92),
        96..=100 => (Fma, 96),
        101..=104 => (Mul, 101),
        _ => return,
    };
    let form = match row - start {
        0 => Form::Register,
        1 => Form::Short,
        2 => Form::Bank,
        3 if math == Fma => Form::RegBank,
        _ => Form::Full,
    };
    let op = Op {
        raw: lo,
        math,
        form,
    };
    let mut p = Program(words);
    if row >= 92 {
        op.half(&mut p);
    } else {
        op.scalar(&mut p, row <= 43);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_42_float_rows_append_words() {
        let mut count = 0;
        for row in 0..=295 {
            let expected =
                matches!(row, 30..=32 | 34..=43 | 57..=60 | 68..=72 | 76..=82 | 92..=104);
            count += usize::from(expected);
            for raw in [0, u64::MAX, 0x15f3_7864_bf10_68a7] {
                let mut words = vec![17, 23];
                plan(row, raw, 0, &mut words);
                assert_eq!(&words[..2], &[17, 23]);
                assert_eq!(words.len() > 2, expected, "row {row}");
                if expected {
                    assert_eq!(words[2] & 255, raw as u8 as i32);
                }
            }
        }
        assert_eq!(count, 42);
    }
    // Inspect the same packed words the managed reader sees, consuming
    // immediate payloads so their low bits cannot look like step tags.
    struct Trace(Vec<(u32, u32, u32)>);
    impl Trace {
        fn new(row: u32, raw: u64) -> Self {
            let mut words = vec![];
            plan(row, raw, 0, &mut words);
            let mut it = words[1..].iter().map(|&v| v as u32);
            let mut steps = vec![];
            while let Some(w) = it.next() {
                let tag = w & 255;
                let (tag, arg) = if tag == Step::Immediate as u32 {
                    (tag, it.next().unwrap())
                } else if tag == Step::AlignedConstant as u32 {
                    (Step::Immediate as u32, w & !0x7ff)
                } else {
                    (tag, w >> 11)
                };
                steps.push((tag, w >> 8 & 7, arg));
            }
            Self(steps)
        }

        fn args(&self, step: Step) -> Vec<u32> {
            self.0
                .iter()
                .filter_map(|&(tag, _, arg)| (tag == step as u32).then_some(arg))
                .collect()
        }

        fn ops(&self) -> Vec<u32> {
            self.0
                .iter()
                .filter_map(|&(tag, _, arg)| {
                    (Step::Unary as u32..=Step::Ternary as u32)
                        .contains(&tag)
                        .then_some(arg & 511)
                })
                .collect()
        }
    }

    #[test]
    fn rc_and_full_immediate_forms_route_the_addend_differently() {
        let raw = 9 | (12 << 8) | (0x7fffd << 20) | (37 << 39);
        let bank = 0x7fffd;
        let trace = Trace::new(71, raw);
        assert_eq!(trace.args(Step::Register), [12, 37]);
        assert_eq!(trace.args(Step::Bank), [bank]);
        assert_eq!(trace.0[2].1, C);
        assert_eq!(trace.ops(), [FMA]);
        let double = Trace::new(37, raw);
        assert_eq!(double.args(Step::RegisterPair), [0x0d0c, 0x2525]);
        assert_eq!(double.args(Step::BankPair), [bank]);
        assert_eq!(double.0[2].1, C);
        assert_eq!(double.ops(), [FMA]);
        let trace = Trace::new(72, raw);
        assert_eq!(trace.args(Step::Register), [12, 9]);
        assert_eq!(trace.args(Step::Immediate), [(raw >> 20) as u32]);
        assert_eq!(trace.0[1].1, B);
        let split = Trace::new(58, (1 << 56) | (0x12345 << 20));
        assert_eq!(split.args(Step::Immediate), [0x9234_5000]);
    }

    #[test]
    fn double_register_pairs_and_cbuf_offsets_never_carry_into_other_fields() {
        for reg in 0..256 {
            let raw = u64::from(reg | reg << 8) | (0x7ffff << 20) | (1 << 56);
            let trace = Trace::new(32, raw);
            assert_eq!(trace.args(Step::RegisterPair), [reg | ((reg | 1) << 8)]);
            assert_eq!(trace.args(Step::BankPair), [0x7ffff]);
            let mut words = vec![];
            plan(32, raw, 0, &mut words);
            assert_eq!(words[0] >> 10, 0x4000);
            assert_eq!(words[0] & 255, reg as i32);
            let imm = Trace::new(31, raw);
            assert_eq!(imm.args(Step::ImmediatePair), [0xfffff]);
            assert_eq!(imm.ops(), [ADD]);
        }
    }

    #[test]
    fn aligned_literal_uses_one_word_without_losing_sign_or_nan_payload() {
        let mut words = vec![];
        for n in 0..256u32 {
            let bits = (n << 24) | (n << 11);
            words.clear();
            Program(&mut words).constant(7, bits);
            assert_eq!(words.len(), 1);
            assert_eq!(words[0] as u32 & !0x7ff, bits);
            words.clear();
            Program(&mut words).constant(7, bits | 1);
            assert_eq!(words.len(), 2);
            assert_eq!(words[1] as u32, bits | 1);
        }
    }

    #[test]
    fn fmul_rounding_scale_and_flush_matrix() {
        for row in [79, 80, 81] {
            for round in 0..4 {
                for scale in 0..8 {
                    for mode in 0..4 {
                        let raw = round << 39 | scale << 41 | mode << 44;
                        let trace = Trace::new(row, raw);
                        let defer = round == 3 && scale == 0;
                        let flush = round != 0 && matches!(mode, 1 | 2);
                        let zero = mode == 2;
                        if defer {
                            let flags = 1 | u32::from(flush) << 1 | u32::from(zero) << 2;
                            assert_eq!(trace.args(Step::Deferred), [flags]);
                            assert_eq!(trace.ops(), [MUL]);
                        } else {
                            assert!(trace.args(Step::Deferred).is_empty());
                        }
                        assert_eq!(
                            trace.args(Step::Flush).len(),
                            if flush && !defer { 3 } else { 0 }
                        );
                        assert_eq!(
                            trace.args(Step::ZeroFactor).len(),
                            usize::from(zero && !defer)
                        );
                        assert_eq!(
                            trace.args(Step::InvalidScale).len(),
                            usize::from(scale == 7)
                        );
                        if scale != 0 {
                            let factor = [0f32, 0.5, 0.25, 0.125, 8., 4., 2., 1.][scale as usize];
                            assert!(trace.0.contains(&(
                                Step::Immediate as u32,
                                4,
                                factor.to_bits()
                            )));
                        }
                        if round != 0 && !defer {
                            assert_eq!(trace.args(Step::RoundedMul), [round as u32]);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn minmax_preserves_negative_zero_and_constant_predicates() {
        let pair = (2 << 8) | (3 << 20);
        for pred in 0..8 {
            let trace = Trace::new(76, pair | (pred << 39));
            assert_eq!(trace.args(Step::Predicate), [pred as u32]);
            let inverted = Trace::new(38, pair | ((pred | 8) << 39));
            assert_eq!(inverted.args(Step::InvertedPredicate), [pred as u32]);
        }
        assert_eq!(
            Trace::new(76, pair).ops(),
            [OR, SHL, EQ, MIN, SELECT, AND, MAX, SELECT, SELECT]
        );
        assert_eq!(
            Trace::new(76, pair | (7 << 39)).ops(),
            [OR, SHL, EQ, MIN, SELECT]
        );
        assert_eq!(
            Trace::new(76, pair | (15 << 39)).ops(),
            [OR, SHL, EQ, AND, MAX, SELECT]
        );
        let same = (2 << 8) | (2 << 20);
        assert_eq!(Trace::new(76, same).args(Step::Move), [A]);
        assert_eq!(
            Trace::new(76, same | (1 << 45)).ops(),
            [NEG, ABS, NEG, SELECT]
        );
        assert_eq!(Trace::new(38, pair).ops(), [MIN, MAX, SELECT]);
        let both_abs = pair | (1 << 46) | (1 << 49);
        assert_eq!(Trace::new(76, both_abs).ops(), [ABS, ABS, MIN, MAX, SELECT]);
    }

    #[test]
    fn half_arithmetic_obeys_swizzles_flags_and_merge_formats() {
        for format in 0..4 {
            for a in 0..4 {
                for b in 0..4 {
                    for mods in 0..32u64 {
                        let raw = format << 49
                            | a << 47
                            | b << 28
                            | (mods & 1) << 44
                            | (mods & 2) << 42
                            | (mods & 28) << 28;
                        let trace = Trace::new(92, raw);
                        if format == 0 && a != 1 && b != 1 {
                            let flags =
                                a | (mods & 3) << 2 | b << 4 | (mods & 12) << 4 | (mods & 16) << 8;
                            assert_eq!(trace.args(Step::HalfAdd), [flags as u32]);
                        } else {
                            assert!(trace.args(Step::HalfAdd).is_empty());
                            let ops = trace.ops();
                            assert_eq!(ops.iter().filter(|&&op| op == ADD).count(), 2);
                            assert_eq!(ops.last() == Some(&PACK_HALF), format != 1);
                        }
                    }
                }
            }
        }
        let both_rz = Trace::new(92, (255 << 8) | (255 << 20));
        assert!(both_rz.args(Step::HalfAdd).is_empty());
    }

    #[test]
    fn half_literals_preserve_all_classes_and_payloads() {
        for bits in 0..=u16::MAX {
            let exponent = (bits >> 10) & 31;
            let mantissa = bits & 1023;
            let positive = match (exponent, mantissa) {
                (31, 0) => f32::INFINITY.to_bits(),
                (31, _) => 0x7fc0_0000 | u32::from(mantissa) << 13,
                (0, _) => (f32::from(mantissa) / 16_777_216.).to_bits(),
                _ => (f32::from(1024 + mantissa) * 2f32.powi(i32::from(exponent) - 25)).to_bits(),
            };
            assert_eq!(
                crate::folding::half(bits) as u32,
                positive | (u32::from(bits >> 15) << 31)
            );
        }
    }
}
