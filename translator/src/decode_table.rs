// SPDX-License-Identifier: MIT
//! Maxwell opcode dispatch, adapted from Ryujinx.Graphics.Shader/Decoders/
//! {InstTable,InstName,InstProps}.cs. Copyright (c) Ryujinx Team and Contributors.
//!
//! Keep registration order stable. A row selects the matching operand plan,
//! the emitter, and the name and flags used by graph discovery.

const SLOTS: usize = 1 << 14;
const ROWS: usize = 295; // 294 registrations and the invalid instruction.

// InstProps in the pinned shader interface.
const RD: u16 = 1;
const RD2: u16 = 1 << 1;
const RA: u16 = 1 << 2;
const RB: u16 = 1 << 3;
const RB2: u16 = 1 << 4;
const IB: u16 = 1 << 5;
const RC: u16 = 1 << 6;
const PD: u16 = 1 << 7;
const LPD: u16 = 2 << 7;
const SPD: u16 = 3 << 7;
const TPD: u16 = 4 << 7;
const VPD: u16 = 5 << 7;
const PDN: u16 = 1 << 10;
const PS: u16 = 1 << 11;
pub(crate) const TEX: u16 = 1 << 12;
const TEX_B: u16 = 1 << 13;
pub(crate) const BRA: u16 = 1 << 14;
const NO_PRED: u16 = 1 << 15;

#[derive(Clone, Copy)]
struct Encoding {
    value: u16,
    wild: u16,
    metadata: u32,
}

impl Encoding {
    const fn new(value: u16, mask: u16, name: u8, flags: u16) -> Self {
        // Express encodings as the high halfword seen in a shader dump.
        // Bits 49 and 48 are operands and never participate in dispatch.
        assert!(value & !mask == 0 && mask & 3 == 0);
        Self {
            value: value >> 2,
            wild: !mask >> 2,
            metadata: name as u32 | ((flags as u32) << 8),
        }
    }
}

// An instruction name can have several operand forms, each with a
// different prefix. Keep its numeric ID in just one place.
macro_rules! maxwell {
    ($( $name:ident = $id:literal => $( ($value:literal, $mask:literal, $flags:expr) ),+ ; )+) => {
        #[repr(u8)]
        #[derive(Clone, Copy)]
        pub(crate) enum Name { $( $name = $id, )+ }
        impl Name {
            pub(crate) fn as_str(id: u8) -> &'static str {
                match id { $( $id => stringify!($name), )+ _ => "Invalid" }
            }
        }
        const ENCODINGS: [Encoding; ROWS - 1] = [
            $( $( Encoding::new($value, $mask, Name::$name as u8, $flags), )+ )+
        ];
    };
}

// InstName => (value, comparison mask, InstProps) in registration order.
maxwell! {
    Al2p = 1 => (0xefa0, 0xfff8, RD | RA);
    Ald = 2 => (0xefd8, 0xfff8, RD | RA);
    Ast = 3 => (0xeff0, 0xfff8, RA | RB2 | RC);
    Atom = 4 => (0xed00, 0xff00, RD | RA | RB);
    AtomCas = 5 => (0xeef0, 0xfff0, RD | RA | RB);
    Atoms = 6 => (0xec00, 0xff00, RD | RA | RB);
    AtomsCas = 7 => (0xee00, 0xff80, RD | RA | RB);
    B2r = 8 => (0xf0b8, 0xfff8, RD | RA | VPD);
    Bar = 9 => (0xf0a8, 0xfff8, RA | PS);
    Bfe = 10 =>
        (0x5c00, 0xfff8, RD | RA | RB),
        (0x3800, 0xfef8, RD | RA | IB),
        (0x4c00, 0xfff8, RD | RA);
    Bfi = 11 =>
        (0x5bf0, 0xfff8, RD | RA | RB | RC),
        (0x36f0, 0xfef8, RD | RA | IB | RC),
        (0x4bf0, 0xfff8, RD | RA | RC),
        (0x53f0, 0xfff8, RD | RA | RC);
    Bpt = 12 => (0xe3a0, 0xfff0, NO_PRED);
    Bra = 13 => (0xe240, 0xfff0, BRA);
    Brk = 14 => (0xe340, 0xfff0, BRA);
    Brx = 15 => (0xe250, 0xfff0, RA | BRA);
    Cal = 16 => (0xe260, 0xfff0, BRA | NO_PRED);
    Cctl = 17 => (0xef60, 0xffe0, RA);
    Cctll = 18 => (0xef80, 0xfff8, RA);
    Cctlt = 19 =>
        (0xebf0, 0xfff8, 0),
        (0xebe8, 0xfff8, RC);
    Cont = 20 => (0xe350, 0xfff0, BRA);
    Cset = 21 => (0x5098, 0xfff8, RD | PS);
    Csetp = 22 => (0x50a0, 0xfff8, PD | PDN | PS);
    Cs2r = 23 => (0x50c8, 0xfff8, RD);
    Dadd = 24 =>
        (0x5c70, 0xfff8, RD | RA | RB),
        (0x3870, 0xfef8, RD | RA | IB),
        (0x4c70, 0xfff8, RD | RA);
    Depbar = 25 => (0xf0f0, 0xfff8, 0);
    Dfma = 26 =>
        (0x5b70, 0xfff0, RD | RA | RB | RC),
        (0x3670, 0xfef0, RD | RA | IB | RC),
        (0x4b70, 0xfff0, RD | RA | RC),
        (0x5370, 0xfff0, RD | RA | RC);
    Dmnmx = 27 =>
        (0x5c50, 0xfff8, RD | RA | RB | PS),
        (0x3850, 0xfef8, RD | RA | IB | PS),
        (0x4c50, 0xfff8, RD | RA | PS);
    Dmul = 28 =>
        (0x5c80, 0xfff8, RD | RA | RB),
        (0x3880, 0xfef8, RD | RA | IB),
        (0x4c80, 0xfff8, RD | RA);
    Dset = 29 =>
        (0x5900, 0xff80, RD | RA | RB | PS),
        (0x3200, 0xfe80, RD | RA | IB | PS),
        (0x4900, 0xff80, RD | RA | PS);
    Dsetp = 30 =>
        (0x5b80, 0xfff0, RA | RB | PD | PDN | PS),
        (0x3680, 0xfef0, RA | IB | PD | PDN | PS),
        (0x4b80, 0xfff0, RA | PD | PDN | PS);
    Exit = 31 => (0xe300, 0xfff0, BRA);
    F2f = 32 =>
        (0x5ca8, 0xfff8, RD | RB),
        (0x38a8, 0xfef8, RD | IB),
        (0x4ca8, 0xfff8, RD);
    F2i = 33 =>
        (0x5cb0, 0xfff8, RD | RB),
        (0x38b0, 0xfef8, RD | IB),
        (0x4cb0, 0xfff8, RD);
    Fadd = 34 =>
        (0x5c58, 0xfff8, RD | RA | RB),
        (0x3858, 0xfef8, RD | RA | IB),
        (0x4c58, 0xfff8, RD | RA);
    Fadd32i = 35 => (0x0800, 0xfc00, RD | RA);
    Fchk = 36 =>
        (0x5c88, 0xfff8, RA | RB | PD),
        (0x3888, 0xfef8, RA | IB | PD),
        (0x4c88, 0xfff8, RA | PD);
    Fcmp = 37 =>
        (0x5ba0, 0xfff0, RD | RA | RB | RC),
        (0x36a0, 0xfef0, RD | RA | IB | RC),
        (0x4ba0, 0xfff0, RD | RA | RC),
        (0x53a0, 0xfff0, RD | RA | RC);
    Ffma = 38 =>
        (0x5980, 0xff80, RD | RA | RB | RC),
        (0x3280, 0xfe80, RD | RA | IB | RC),
        (0x4980, 0xff80, RD | RA | RC),
        (0x5180, 0xff80, RD | RA | RC);
    Ffma32i = 39 => (0x0c00, 0xfc00, RD | RA);
    Flo = 40 =>
        (0x5c30, 0xfff8, RD | RB),
        (0x3830, 0xfef8, RD | IB),
        (0x4c30, 0xfff8, RD);
    Fmnmx = 41 =>
        (0x5c60, 0xfff8, RD | RA | RB | PS),
        (0x3860, 0xfef8, RD | RA | IB | PS),
        (0x4c60, 0xfff8, RD | RA | PS);
    Fmul = 42 =>
        (0x5c68, 0xfff8, RD | RA | RB),
        (0x3868, 0xfef8, RD | RA | IB),
        (0x4c68, 0xfff8, RD | RA);
    Fmul32i = 43 => (0x1e00, 0xff00, RD | RA);
    Fset = 44 =>
        (0x5800, 0xff00, RD | RA | RB | PS),
        (0x3000, 0xfe00, RD | RA | IB | PS),
        (0x4800, 0xff00, RD | RA | PS);
    Fsetp = 45 =>
        (0x5bb0, 0xfff0, RA | RB | PD | PDN | PS),
        (0x36b0, 0xfef0, RA | IB | PD | PDN | PS),
        (0x4bb0, 0xfff0, RA | PD | PDN | PS);
    Fswzadd = 46 => (0x50f8, 0xfff8, RD | RA | RB);
    Getcrsptr = 47 => (0xe2c0, 0xfff0, RD | NO_PRED);
    Getlmembase = 48 => (0xe2d0, 0xfff0, RD | NO_PRED);
    Hadd2 = 49 =>
        (0x5d10, 0xfff8, RD | RA),
        (0x7a00, 0xfe80, RD | RA | IB),
        (0x7a80, 0xfe80, RD | RA);
    Hadd232i = 50 => (0x2c00, 0xfe00, RD | RA);
    Hfma2 = 51 =>
        (0x5d00, 0xfff8, RD | RA | RB | RC),
        (0x7000, 0xf880, RD | RA | IB | RC),
        (0x7080, 0xf880, RD | RA | RC),
        (0x6080, 0xf880, RD | RA | RC),
        (0x2800, 0xfe00, RD | RA);
    Hmul2 = 52 =>
        (0x5d08, 0xfff8, RD | RA | RB),
        (0x7800, 0xfe80, RD | RA | IB),
        (0x7880, 0xfe80, RD | RA);
    Hmul232i = 53 => (0x2a00, 0xfe00, RD | RA);
    Hset2 = 54 =>
        (0x5d18, 0xfff8, RD | RA | RB | PS),
        (0x7c00, 0xfe80, RD | RA | IB | PS),
        (0x7c80, 0xfe80, RD | RA | PS);
    Hsetp2 = 55 =>
        (0x5d20, 0xfff8, RA | RB | PD | PDN | PS),
        (0x7e00, 0xfe80, RA | IB | PD | PDN | PS),
        (0x7e80, 0xfe80, RA | PD | PDN | PS);
    I2f = 56 =>
        (0x5cb8, 0xfff8, RD | RB),
        (0x38b8, 0xfef8, RD | IB),
        (0x4cb8, 0xfff8, RD);
    I2i = 57 =>
        (0x5ce0, 0xfff8, RD | RB),
        (0x38e0, 0xfef8, RD | IB),
        (0x4ce0, 0xfff8, RD);
    Iadd = 58 =>
        (0x5c10, 0xfff8, RD | RA | RB),
        (0x3810, 0xfef8, RD | RA | IB),
        (0x4c10, 0xfff8, RD | RA);
    Iadd32i = 59 => (0x1c00, 0xfe00, RD | RA);
    Iadd3 = 60 =>
        (0x5cc0, 0xfff0, RD | RA | RB | RC),
        (0x38c0, 0xfef0, RD | RA | IB | RC),
        (0x4cc0, 0xfff0, RD | RA | RC);
    Icmp = 61 =>
        (0x5b40, 0xfff0, RD | RA | RB | RC),
        (0x3640, 0xfef0, RD | RA | IB | RC),
        (0x4b40, 0xfff0, RD | RA | RC),
        (0x5340, 0xfff0, RD | RA | RC);
    Ide = 62 => (0xe390, 0xfff0, NO_PRED);
    Idp = 63 =>
        (0x53f8, 0xfff8, RD | RA | RB | RC),
        (0x53d8, 0xfff8, RD | RA | RC);
    Imad = 64 =>
        (0x5a00, 0xff80, RD | RA | RB | RC),
        (0x3400, 0xfe80, RD | RA | IB | RC),
        (0x4a00, 0xff80, RD | RA | RC),
        (0x5200, 0xff80, RD | RA | RC);
    Imad32i = 65 => (0x1000, 0xfc00, RD | RA);
    Imadsp = 66 =>
        (0x5a80, 0xff80, RD | RA | RB | RC),
        (0x3480, 0xfe80, RD | RA | IB | RC),
        (0x4a80, 0xff80, RD | RA | RC),
        (0x5280, 0xff80, RD | RA | RC);
    Imnmx = 67 =>
        (0x5c20, 0xfff8, RD | RA | RB | PS),
        (0x3820, 0xfef8, RD | RA | IB | PS),
        (0x4c20, 0xfff8, RD | RA | PS);
    Imul = 68 =>
        (0x5c38, 0xfff8, RD | RA | RB),
        (0x3838, 0xfef8, RD | RA | IB),
        (0x4c38, 0xfff8, RD | RA);
    Imul32i = 69 => (0x1f00, 0xff00, RD | RA);
    Ipa = 70 => (0xe000, 0xff00, RD | RA | RB | RC);
    Isberd = 71 => (0xefd0, 0xfff8, RD | RA);
    Iscadd = 72 =>
        (0x5c18, 0xfff8, RD | RA | RB),
        (0x3818, 0xfef8, RD | RA | IB),
        (0x4c18, 0xfff8, RD | RA);
    Iscadd32i = 73 => (0x1400, 0xfc00, RD | RA);
    Iset = 74 =>
        (0x5b50, 0xfff0, RD | RA | RB | PS),
        (0x3650, 0xfef0, RD | RA | IB | PS),
        (0x4b50, 0xfff0, RD | RA | PS);
    Isetp = 75 =>
        (0x5b60, 0xfff0, RA | RB | PD | PDN | PS),
        (0x3660, 0xfef0, RA | IB | PD | PDN | PS),
        (0x4b60, 0xfff0, RA | PD | PDN | PS);
    Jcal = 76 => (0xe220, 0xfff0, BRA);
    Jmp = 77 => (0xe210, 0xfff0, RA | BRA);
    Jmx = 78 => (0xe200, 0xfff0, RA | BRA);
    Kil = 79 => (0xe330, 0xfff0, BRA);
    Ld = 80 => (0x8000, 0xe000, RD | RA);
    Ldc = 81 => (0xef90, 0xfff8, RD | RA);
    Ldg = 82 => (0xeed0, 0xfff8, RD | RA);
    Ldl = 83 => (0xef40, 0xfff8, RD | RA);
    Lds = 84 => (0xef48, 0xfff8, RD | RA);
    Lea = 85 =>
        (0x5bd0, 0xfff8, RD | RA | RB | LPD),
        (0x36d0, 0xfef8, RD | RA | IB | LPD),
        (0x4bd0, 0xfff8, RD | RA | LPD);
    LeaHi = 86 =>
        (0x5bd8, 0xfff8, RD | RA | RB | RC | LPD),
        (0x1800, 0xfc00, RD | RA | RC | LPD);
    Lepc = 87 => (0x50d0, 0xfff8, 0);
    Longjmp = 88 => (0xe310, 0xfff0, BRA);
    Lop = 89 =>
        (0x5c40, 0xfff8, RD | RA | RB | LPD),
        (0x3840, 0xfef8, RD | RA | IB | LPD),
        (0x4c40, 0xfff8, RD | RA | LPD);
    Lop3 = 90 =>
        (0x5be0, 0xfff8, RD | RA | RB | RC | LPD),
        (0x3c00, 0xfc00, RD | RA | IB | RC),
        (0x0200, 0xfe00, RD | RA | RC);
    Lop32i = 91 => (0x0400, 0xfc00, RD | RA);
    Membar = 92 => (0xef98, 0xfff8, 0);
    Mov = 93 =>
        (0x5c98, 0xfff8, RD | RA),
        (0x3898, 0xfef8, RD | IB),
        (0x4c98, 0xfff8, RD);
    Mov32i = 94 => (0x0100, 0xfff0, RD);
    Mufu = 95 => (0x5080, 0xfff8, RD | RA);
    Nop = 96 => (0x50b0, 0xfff8, 0);
    Out = 97 =>
        (0xfbe0, 0xfff8, RD | RA | RB),
        (0xf6e0, 0xfef8, RD | RA | IB),
        (0xebe0, 0xfff8, RD | RA);
    P2r = 98 =>
        (0x5ce8, 0xfff8, RD | RA | RB),
        (0x38e8, 0xfef8, RD | RA | IB),
        (0x4ce8, 0xfff8, RD | RA);
    Pbk = 99 => (0xe2a0, 0xfff0, NO_PRED);
    Pcnt = 100 => (0xe2b0, 0xfff0, NO_PRED);
    Pexit = 101 => (0xe230, 0xfff0, 0);
    Pixld = 102 => (0xefe8, 0xfff8, RD | RA | VPD);
    Plongjmp = 103 => (0xe280, 0xfff0, BRA | NO_PRED);
    Popc = 104 =>
        (0x5c08, 0xfff8, RD | RB),
        (0x3808, 0xfef8, RD | IB),
        (0x4c08, 0xfff8, RD);
    Pret = 105 => (0xe270, 0xfff0, NO_PRED);
    Prmt = 106 =>
        (0x5bc0, 0xfff0, RD | RA | RB | RC),
        (0x36c0, 0xfef0, RD | RA | IB | RC),
        (0x4bc0, 0xfff0, RD | RA | RC),
        (0x53c0, 0xfff0, RD | RA | RC);
    Pset = 107 => (0x5088, 0xfff8, RD | PS);
    Psetp = 108 => (0x5090, 0xfff8, PD | PDN | PS);
    R2b = 109 => (0xf0c0, 0xfff8, RB);
    R2p = 110 =>
        (0x5cf0, 0xfff8, RA | RB),
        (0x38f0, 0xfef8, RA | IB),
        (0x4cf0, 0xfff8, RA);
    Ram = 111 => (0xe380, 0xfff0, NO_PRED);
    Red = 112 => (0xebf8, 0xfff8, RA | RB2);
    Ret = 113 => (0xe320, 0xfff0, BRA);
    Rro = 114 =>
        (0x5c90, 0xfff8, RD | RB),
        (0x3890, 0xfef8, RD | IB),
        (0x4c90, 0xfff8, RD);
    Rtt = 115 => (0xe360, 0xfff0, NO_PRED);
    S2r = 116 => (0xf0c8, 0xfff8, RD);
    Sam = 117 => (0xe370, 0xfff0, NO_PRED);
    Sel = 118 =>
        (0x5ca0, 0xfff8, RD | RA | RB | PS),
        (0x38a0, 0xfef8, RD | RA | IB | PS),
        (0x4ca0, 0xfff8, RD | RA | PS);
    Setcrsptr = 119 => (0xe2e0, 0xfff0, RA | NO_PRED);
    Setlmembase = 120 => (0xe2f0, 0xfff0, RA | NO_PRED);
    Shf = 121 =>
        (0x5bf8, 0xfff8, RD | RA | RB | RC),
        (0x5cf8, 0xfff8, RD | RA | RB | RC),
        (0x36f8, 0xfef8, RD | RA | IB | RC),
        (0x38f8, 0xfef8, RD | RA | IB | RC);
    Shfl = 125 => (0xef10, 0xfff8, RD | RA | RB | RC | LPD);
    Shl = 126 =>
        (0x5c48, 0xfff8, RD | RA | RB),
        (0x3848, 0xfef8, RD | RA | IB),
        (0x4c48, 0xfff8, RD | RA);
    Shr = 127 =>
        (0x5c28, 0xfff8, RD | RA | RB),
        (0x3828, 0xfef8, RD | RA | IB),
        (0x4c28, 0xfff8, RD | RA);
    Ssy = 128 => (0xe290, 0xfff0, NO_PRED);
    St = 129 => (0xa000, 0xe000, RD | RA);
    Stg = 130 => (0xeed8, 0xfff8, RD | RA);
    Stl = 131 => (0xef50, 0xfff8, RD | RA);
    Stp = 132 => (0xeea0, 0xfff8, NO_PRED);
    Sts = 133 => (0xef58, 0xfff8, RD | RA);
    SuatomB = 134 => (0xea70, 0xfff8, RD | RA | RB | RC);
    Suatom = 135 => (0xea00, 0xff40, RD | RA | RB);
    SuatomB2 = 136 => (0xeb80, 0xffc0, RD | RA | RB | RC);
    SuatomCasB = 137 => (0xead0, 0xfff8, RD | RA | RB | RC | SPD);
    SuatomCas = 138 => (0xea80, 0xfe80, RD | RA | RB | SPD);
    SuldDB = 139 => (0xeb10, 0xfff8, RD | RA | RC | SPD | TEX_B);
    SuldD = 140 => (0xeb18, 0xfff8, RD | RA | SPD | TEX);
    SuldB = 141 => (0xeb00, 0xfff8, RD | RA | RC | SPD | TEX_B);
    Suld = 142 => (0xeb08, 0xfff8, RD | RA | SPD | TEX);
    SuredB = 143 => (0xeb50, 0xfff8, RD | RA | RC);
    Sured = 144 => (0xeb58, 0xfff8, RD | RA);
    SustDB = 145 => (0xeb30, 0xfff8, RD | RA | RC | TEX_B);
    SustD = 146 => (0xeb38, 0xfff8, RD | RA | TEX);
    SustB = 147 => (0xeb20, 0xfff8, RD | RA | RC | TEX_B);
    Sust = 148 => (0xeb28, 0xfff8, RD | RA | TEX);
    Sync = 149 => (0xf0f8, 0xfff8, BRA);
    Tex = 150 => (0xc000, 0xf800, RD | RA | RB | TPD | TEX);
    TexB = 151 => (0xde80, 0xffc0, RD | RA | RB | TPD | TEX_B);
    Texs = 152 => (0xd800, 0xfe00, RD | RD2 | RA | RB | TEX);
    TexsF16 = 153 => (0xd000, 0xfe00, RD | RD2 | RA | RB | TEX);
    Tld = 154 => (0xdc00, 0xff00, RD | RA | RB | TPD | TEX);
    TldB = 155 => (0xdd00, 0xff00, RD | RA | RB | TPD | TEX_B);
    Tlds = 156 => (0xda00, 0xfe00, RD | RD2 | RA | RB | TEX);
    TldsF16 = 157 => (0xd200, 0xfe00, RD | RD2 | RA | RB | TEX);
    Tld4 = 158 => (0xc800, 0xfc00, RD | RA | RB | TPD | TEX);
    Tld4B = 159 => (0xdec0, 0xffc0, RD | RA | RB | TPD | TEX_B);
    Tld4s = 160 => (0xdf00, 0xffc0, RD | RD2 | RA | RB | TEX);
    Tld4sF16 = 161 => (0xdf80, 0xffc0, RD | RD2 | RA | RB | TEX);
    Tmml = 162 => (0xdf58, 0xfff8, RD | RA | RB | TEX);
    TmmlB = 163 => (0xdf60, 0xfff8, RD | RA | RB | TEX_B);
    Txa = 164 => (0xdf40, 0xfff8, RD | RA | TEX);
    Txd = 165 => (0xde00, 0xff80, RD | RA | RB | TPD | TEX);
    TxdB = 166 => (0xde40, 0xffc0, RD | RA | RB | TPD | TEX_B);
    Txq = 167 => (0xdf48, 0xfff8, RD | RA | TEX);
    TxqB = 168 => (0xdf50, 0xfff8, RD | RA | TEX_B);
    Vabsdiff = 169 => (0x5400, 0xff00, RD | RA | RB | RC);
    Vabsdiff4 = 170 => (0x5000, 0xff80, RD | RA | RB | RC);
    Vadd = 171 => (0x2000, 0xfc00, RD | RA | RB | RC);
    Vmad = 172 => (0x5f00, 0xff00, RD | RA | RB | RC);
    Vmnmx = 173 => (0x3a00, 0xfe00, RD | RA | RB | RC);
    Vote = 174 => (0x50d8, 0xfff8, RD | VPD | PS);
    Votevtg = 175 => (0x50e0, 0xfff8, 0);
    Vset = 176 => (0x4000, 0xfe00, RD | RA | RB | RC);
    Vsetp = 177 => (0x50f0, 0xfff8, RA | RB | PD | PDN | PS);
    Vshl = 178 => (0x5700, 0xff00, RD | RA | RB | RC);
    Vshr = 179 => (0x5600, 0xff00, RD | RA | RB | RC);
    Xmad = 180 =>
        (0x5b00, 0xffc0, RD | RA | RB | RC),
        (0x3600, 0xfec0, RD | RA | IB | RC),
        (0x4e00, 0xfe00, RD | RA | RC),
        (0x5100, 0xff80, RD | RA | RC);
}

pub(super) struct Dispatch {
    pub slots: [u16; SLOTS],
    pub metadata: [u32; ROWS],
}

impl Dispatch {
    const fn compile(encodings: &[Encoding]) -> Self {
        assert!(encodings.len() < ROWS);
        let mut table = Self {
            slots: [0; SLOTS],
            metadata: [0; ROWS],
        };
        let mut weight = [u8::MAX; SLOTS];
        let mut i = 0;
        while i < encodings.len() {
            let rule = encodings[i];
            i += 1;
            table.metadata[i] = rule.metadata;

            // Enumerate only wildcard subsets. More fixed bits win. A tie
            // keeps the first registration, including duplicate encodings.
            let cost = rule.wild.count_ones() as u8;
            let mut suffix = rule.wild;
            loop {
                let slot = (rule.value | suffix) as usize;
                if cost < weight[slot] {
                    weight[slot] = cost;
                    table.slots[slot] = i as u16;
                }
                if suffix == 0 {
                    break;
                }
                suffix = (suffix - 1) & rule.wild;
            }
        }
        table
    }
}

pub(super) static TABLE: Dispatch = Dispatch::compile(&ENCODINGS);

/// Copy the immutable prefix and metadata tables for clients of the table ABI.
///
/// # Safety
/// The caller pins disjoint writable arrays of slot_count u16s and
/// row_count u32s. A length mismatch is rejected before either write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_decode_table(
    slots: *mut u16,
    slot_count: i32,
    rows: *mut u32,
    row_count: i32,
) -> i32 {
    if slot_count != SLOTS as i32
        || row_count != ROWS as i32
        || slots.is_null()
        || rows.is_null()
        || !slots.is_aligned()
        || !rows.is_aligned()
    {
        return -1;
    }
    // SAFETY: Both spans have the exact array lengths and the caller
    // guarantees they are pinned, writable, and separate from the static.
    unsafe {
        std::ptr::copy_nonoverlapping(TABLE.slots.as_ptr(), slots, SLOTS);
        std::ptr::copy_nonoverlapping(TABLE.metadata.as_ptr(), rows, ROWS);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, fs, path::Path, ptr::null_mut};

    #[test]
    fn bulk_abi_matches_scalar_lookup_at_every_prefix() {
        let mut slots = vec![u16::MAX; SLOTS];
        let mut rows = [u32::MAX; ROWS];
        // SAFETY: Both output buffers are exclusive and have the declared sizes.
        let status = unsafe {
            feo_ryu_decode_table(
                slots.as_mut_ptr(),
                SLOTS as i32,
                rows.as_mut_ptr(),
                ROWS as i32,
            )
        };
        assert_eq!(status, 0);
        assert_eq!(rows[0], 0);
        let mut hits = [0; ROWS];
        for (slot, &id) in slots.iter().enumerate() {
            // A scan ordered by specificity is independent of subset expansion.
            let expected = ENCODINGS
                .iter()
                .enumerate()
                .filter(|(_, rule)| slot as u16 & !rule.wild == rule.value)
                .min_by_key(|(_, rule)| rule.wild.count_ones())
                .map_or((0, 0), |(index, rule)| (index + 1, rule.metadata));
            let id = usize::from(id);
            assert_eq!((id, rows[id]), expected, "prefix {slot:014b}");
            hits[id] += 1;
        }
        assert_eq!(hits[0], 4122);
        assert!(hits.iter().all(|&count| count != 0));
    }

    #[test]
    fn narrower_patterns_win_and_ties_keep_the_first_form() {
        let table = Dispatch::compile(&[
            Encoding::new(0xe000, 0xf000, 1, RA),
            Encoding::new(0xe000, 0xf800, 2, RB),
            Encoding::new(0xe000, 0xf400, 3, RC),
            Encoding::new(0xe240, 0xfff0, 4, BRA),
            Encoding::new(0xe240, 0xfff0, 5, NO_PRED),
        ]);
        for (prefix, row) in [
            (0, 0),
            (0xec00, 1),
            (0xe400, 2),
            (0xe800, 3),
            (0xe000, 2),
            (0xe24c, 4),
        ] {
            assert_eq!(table.slots[prefix >> 2], row);
        }
        assert_eq!(table.metadata[4], 4 | (BRA as u32) << 8);
        assert_eq!(table.metadata[5], 5 | (NO_PRED as u32) << 8);
    }

    #[test]
    fn bad_abi_leaves_both_arrays_untouched() {
        let mut slots = vec![u16::MAX; SLOTS];
        let mut rows = [u32::MAX; ROWS];
        let s = slots.as_mut_ptr();
        let r = rows.as_mut_ptr();
        let len = SLOTS as i32;
        let count = ROWS as i32;
        for (s, n, r, m) in [
            (s, len - 1, r, count),
            (s, len, r, count + 1),
            (s, -1, r, count),
            (s, len, r, -1),
            (null_mut(), len, r, count),
            (s, len, null_mut(), count),
            (s.wrapping_byte_add(1), len, r, count),
            (s, len, r.wrapping_byte_add(1), count),
        ] {
            // SAFETY: Bad pointers and counts are rejected before any access.
            let status = unsafe { feo_ryu_decode_table(s, n, r, m) };
            assert_eq!(status, -1);
            assert!(slots.iter().all(|&x| x == u16::MAX));
            assert_eq!(rows, [u32::MAX; ROWS]);
        }
    }

    #[test]
    #[ignore = "requires the pinned Ryujinx sources"]
    fn pinned_maxwell_registrations() {
        let dir = Path::new(option_env!("CARGO_MANIFEST_DIR").unwrap_or("translator"))
            .join("../engine/dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Decoders");
        let load = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
        let names = load("InstName.cs");
        let flags = load("InstProps.cs");
        let table = load("InstTable.cs");
        let names: HashMap<_, _> = names
            .lines()
            .filter_map(|line| line.trim().strip_suffix(','))
            .enumerate()
            .map(|(id, line)| (line.split_whitespace().next().unwrap(), id as u32))
            .collect();
        let flags: HashMap<_, _> = flags
            .lines()
            .filter_map(|line| line.trim().strip_suffix(',')?.split_once(" = "))
            .map(|(name, value)| {
                let (base, shift) = value.split_once(" << ").unwrap_or((value, "0"));
                (
                    name,
                    base.parse::<u32>().unwrap() << shift.parse::<u32>().unwrap(),
                )
            })
            .collect();
        let mut count = 0;
        for line in table
            .lines()
            .filter_map(|line| line.trim().strip_prefix("Add(\""))
        {
            let (bits, declaration) = line.split_once("\",").unwrap();
            let mut parts = declaration
                .strip_suffix(");")
                .unwrap()
                .split(',')
                .map(str::trim);
            let name = names[parts.next().unwrap().strip_prefix("InstName.").unwrap()];
            let emitter = parts.next().unwrap();
            let props = parts
                .next()
                .unwrap_or("InstProps.None")
                .split('|')
                .map(|s| flags[s.trim().strip_prefix("InstProps.").unwrap()])
                .fold(0, |a, b| a | b);
            let mut value = 0u16;
            let mut wild = 0u16;
            for c in bits.bytes().take(14) {
                value = (value << 1) | u16::from(c == b'1');
                wild = (wild << 1) | u16::from(c == b'x');
            }
            let rule = ENCODINGS[count];
            assert_eq!((rule.value, rule.wild), (value, wild), "{emitter}");
            assert_eq!(rule.metadata, name | (props << 8), "{emitter}");
            count += 1;
        }
        assert_eq!(count, ROWS - 1);
    }
}
