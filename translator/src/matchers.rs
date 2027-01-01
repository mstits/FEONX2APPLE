// SPDX-License-Identifier: MIT
//! Maxwell fragment shader interlock helpers, adapted from Ryujinx.Graphics.Shader/
//! Translation/FunctionMatch.cs and Decoders/InstDecoders.cs.
//! Copyright (c) Ryujinx Team and Contributors.

use std::collections::HashMap;

// Every node in the source tree is a root or feeds a later node. Expanding
// even shared operands separately, the largest pattern (FSI end) has 19
// nodes. The bridge omits longer functions before copying any opcodes.
pub(crate) const MAX_NODES: usize = 19;
const UNUSED: u8 = 1;
const BEGIN: u8 = 2;
const END: u8 = 3;

#[derive(Default, Clone, Copy)]
#[repr(C)]
pub struct Function {
    pub(crate) address: u64,
    pub(crate) target: u64,
    pub(crate) end: i32,
    pub(crate) main: u8,
    pub(crate) generated: u8,
    pub(crate) first_call: u8,
    pub(crate) result: u8,
}

#[derive(Default, Clone, Copy)]
#[repr(C)]
pub struct Instruction {
    pub(crate) raw: u64,
    pub(crate) address: u64,
    pub(crate) props: u16,
    pub(crate) name: u8,
    pub(crate) label: u8,
}

// Decoders/InstProps.cs
const RD: u16 = 1;
const RA: u16 = 1 << 2;
const RB: u16 = 1 << 3;
const RB2: u16 = 1 << 4;
const IB: u16 = 1 << 5;
const RC: u16 = 1 << 6;
const PD_MASK: u16 = 7 << 7;
const PS: u16 = 1 << 11;
const NO_PRED: u16 = 1 << 15;

// Decoders/InstName.cs
const BFI: u8 = 11;
const BRA: u8 = 13;
const CAL: u8 = 16;
const FLO: u8 = 40;
const IADD: u8 = 58;
const IADD32I: u8 = 59;
const ISCADD: u8 = 72;
const ISETP: u8 = 75;
const LDG: u8 = 82;
const LOP: u8 = 89;
const LOP32I: u8 = 91;
const MEMBAR: u8 = 92;
const POPC: u8 = 104;
const RED: u8 = 112;
const RET: u8 = 113;
const S2R: u8 = 116;
const SHR: u8 = 127;
const VOTE: u8 = 174;
const XMAD: u8 = 180;

// Fold the five fixed trees bottom-up. Carry only the registers that must
// agree across roots or functions. A shared definition remains available
// after its first use, but no longer appears in the ordered root list.
#[derive(Clone, Copy)]
enum Expr {
    Affinity,
    Ticket,
    ThreadKill,
    Lane,
    AffinityByte,
    TicketByte,
    TicketMask,
    Index,
    IndexV2,
    Address(u8),
    AddressV2(u8),
    AddressHigh(u8),
    Expected(u8),
    Increment(u8),
    InvertedKill,
    Live,
    VoteAny,
    Leading,
    Last(u8),
    Call,
    Guard(u8),
    Load(bool, u8),
    High(bool, u8),
    Equal(bool, u8, u8),
    Ready(u8, u8),
    Label,
    Retry(u8, u8),
    Barrier,
    Killed,
    ExitKilled,
    VoteAll,
    Population,
    LeadingAll,
    Leader,
    Low(u8),
    Merge(u8),
    Product(u8),
    Add(u8, u8),
    Return,
}

#[derive(Clone, Copy)]
enum Source {
    Zero, // PT or RZ
    Arg(u8),
    InvArg(u8),
    Out(Expr),
    Inv(Expr),
    Second(Expr),
}

fn reduce(op: Instruction, src: &[Source], after_label: bool) -> Option<Expr> {
    use Expr::*;
    use Source::*;

    if (op.props & IB != 0) != matches!(op.name, BFI | SHR) {
        return None;
    }
    let raw = op.raw;
    let dst = raw as u8;
    let imm20 = (raw >> 20 & 0x7ffff) | (raw >> 37 & 0x80000);
    let imm32 = (raw >> 20) as u32;
    let cbuf = raw >> 20 & 0x7ffff; // 5-bit slot and 14-bit offset
    let shift = raw >> 39 & 31;
    let cc = raw >> 47 & 1 != 0;
    let no_neg = raw >> 48 & 3 == 0;
    let unsigned_and = raw >> 48 & 1 == 0 && raw >> 45 & 3 == 0;
    let compare = raw >> 49 & 7;
    let xmad = (raw >> 50 & 15, raw >> 35 & 7); // HiloA/Cop, Mrg/Psl/HiloB

    Some(match (op.name, src) {
        (S2R, [Zero]) => match raw >> 20 & 255 {
            0 => Lane,
            15 => Ticket,
            19 => ThreadKill,
            28 => Affinity,
            _ => return None,
        },
        // Both get-address variants use unmodified LOP32I.AND.
        (LOP32I, [Zero, Out(value)]) if raw >> 52 & 63 == 0 => match (imm32, value) {
            (0xff, Affinity) => AffinityByte,
            (0xff, Ticket) => TicketByte,
            (0xfe00, Ticket) => TicketMask,
            _ => return None,
        },
        (ISCADD, [Zero, Out(AffinityByte), Out(TicketByte)]) if !cc && no_neg && shift == 8 => {
            Index
        }
        (BFI, [Zero, Out(Affinity), Out(TicketByte)]) if !cc && imm20 == 0x808 => IndexV2,
        (ISCADD, [Zero, Out(value)]) if cc && no_neg && shift == 2 && cbuf == 404 => match value {
            Index => Address(dst),
            IndexV2 => AddressV2(dst),
            _ => return None,
        },
        (IADD, [Zero, Zero]) if !cc && raw >> 48 & 7 == 0 && raw >> 43 & 1 == 1 && cbuf == 405 => {
            AddressHigh(dst)
        }
        (IADD32I, [Zero, Out(TicketMask)]) if raw >> 52 & 31 == 0 && imm32 == 0x200 => {
            Increment(dst)
        }
        (SHR, [Zero, Out(value)])
            if imm20 == 16 && raw >> 39 & 3 == 1 && raw >> 43 & 3 == 0 && raw >> 48 & 1 == 0 =>
        {
            match value {
                Ticket => Expected(dst),
                Load(order, addr) => High(*order, *addr),
                _ => return None,
            }
        }
        // Predicate output precedes the GPR on LOP and VOTE, even when
        // that predicate is PT. Their GPR uses must therefore select #1.
        (LOP, [Zero, Zero, Out(ThreadKill)]) if !cc && raw >> 39 & 127 == 14 => InvertedKill,
        (ISETP, [Zero, Zero, a, b]) if unsigned_and => match (compare, a, b) {
            (5, Second(InvertedKill), Zero) => Live,
            (5, Out(ThreadKill), Zero) => Killed,
            (2, Out(Leading), Out(Lane)) => Last(dst >> 3 & 7),
            (2, Out(LeadingAll), Out(Lane)) => Leader,
            (2, Out(High(order, addr)), Arg(expected)) => Equal(*order, *addr, *expected),
            _ => return None,
        },
        (VOTE, [Zero, Out(Live)]) if raw >> 48 & 3 == 1 => VoteAny,
        (VOTE, [Zero, Zero]) if raw >> 48 & 3 == 0 => VoteAll,
        (FLO, [Zero, Second(value)]) if raw >> 47 & 3 == 0 && raw >> 40 & 3 == 0 => match value {
            VoteAny => Leading,
            VoteAll => LeadingAll,
            _ => return None,
        },
        (CAL, []) if raw & 0x60 == 0x40 => Call,
        (RET, [pred]) if raw & 31 == 15 => match pred {
            Zero => Return,
            InvArg(p) => Guard(*p),
            Out(Equal(false, addr, expected)) => Ready(*addr, *expected),
            Out(Killed) => ExitKilled,
            _ => return None,
        },
        // LDG is the only order-dependent opcode in the five patterns.
        (LDG, [Zero, Arg(addr)]) if raw >> 45 & 63 == 0b100011 => Load(after_label, *addr),
        (BRA, [Inv(Equal(true, addr, expected)), Out(Label)]) if raw & 63 == 15 => {
            Retry(*addr, *expected)
        }
        (MEMBAR, [Zero]) if raw >> 8 & 3 == 3 => Barrier,
        (POPC, [Zero, Second(VoteAll)]) if raw >> 40 & 1 == 0 => Population,
        (XMAD, [Zero, Arg(inc), Out(Population), Zero]) => match xmad {
            (0, 0) => Low(*inc),
            (0, 5) => Merge(*inc),
            _ => return None,
        },
        (XMAD, [Zero, Arg(inc), Out(Merge(m)), Out(Low(l))])
            if xmad == (12, 3) && inc == m && m == l =>
        {
            Product(*inc)
        }
        (RED, [Out(Leader), Arg(addr), Out(Product(inc))])
            if raw >> 48 & 1 == 1 && raw >> 20 & 63 == 0 =>
        {
            Add(*addr, *inc)
        }
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum Helper {
    Address([u8; 3]),
    Warp(u8),
    Begin(u8, u8, u8),
    End(u8, u8, u8),
}

fn identify(ops: &[Instruction]) -> Option<Helper> {
    use Expr::*;
    use Source::*;

    if !(2..=MAX_NODES).contains(&ops.len()) {
        return None;
    }
    let mut nodes = [Return; MAX_NODES];
    let mut roots = (1u32 << ops.len()) - 1;
    let mut label = None;
    // Zero means undefined. The other entries encode node index + 1,
    // with bit 7 selecting a second output.
    let mut preds = [0u8; 8];
    let mut gprs = [0u8; 256];
    for (index, &op) in ops.iter().enumerate() {
        if op.label != 0 {
            if label.replace(op.address).is_some() {
                return None;
            }
            nodes[index] = Label;
            continue;
        }
        let mut sources = [Zero; 4];
        let mut count = 0;
        let mut read = |defs: &[u8], reg: u8, invert: bool| {
            let slot = sources.get_mut(count)?;
            count += 1;
            let def = defs[reg as usize];
            if def == 0 {
                if (reg as usize) + 1 != defs.len() {
                    *slot = if invert { InvArg(reg) } else { Arg(reg) };
                }
            } else {
                let origin = (def & 127) as usize - 1;
                roots &= !(1 << origin);
                let expr = nodes[origin];
                *slot = if invert {
                    Inv(expr)
                } else if def & 128 != 0 {
                    Second(expr)
                } else {
                    Out(expr)
                };
            }
            Some(())
        };
        let raw = op.raw;
        let props = op.props;
        if props & NO_PRED == 0 {
            read(&preds, (raw >> 16) as u8 & 7, raw >> 19 & 1 != 0)?;
        }
        if props & PS != 0 {
            read(&preds, (raw >> 39) as u8 & 7, raw >> 42 & 1 != 0)?;
        }
        if props & RA != 0 {
            read(&gprs, (raw >> 8) as u8, false)?;
        }
        if props & (RB | RB2) != 0 {
            let shift = if props & RB2 == 0 { 20 } else { 0 };
            read(&gprs, (raw >> shift) as u8, false)?;
        }
        if props & RC != 0 {
            read(&gprs, (raw >> 39) as u8, false)?;
        }
        if op.name == BRA {
            let delta = (((raw >> 20) as i32) << 8) >> 8;
            let target = op.address.wrapping_add_signed(i64::from(delta) + 8);
            if label == Some(target) {
                *sources.get_mut(count)? = Out(Label);
                count += 1;
            }
        }
        nodes[index] = reduce(op, &sources[..count], label.is_some())?;

        let def = index as u8 + 1;
        let pd = (props & PD_MASK) >> 7;
        if pd != 0 {
            let bit = [0, 3, 48, 30, 51, 45][pd as usize];
            let pred = (raw >> bit & 7) as usize;
            if pred != 7 {
                preds[pred] = def;
            }
        }
        let reg = raw as u8;
        if props & RD != 0 && reg != 255 {
            gprs[reg as usize] = def | if pd != 0 { 128 } else { 0 };
        }
    }

    let mut ordered = [Return; 6];
    let mut len = 0;
    while roots != 0 {
        *ordered.get_mut(len)? = nodes[roots.trailing_zeros() as usize];
        len += 1;
        roots &= roots - 1;
    }
    match ordered[..len] {
        [
            Address(addr),
            Expected(expected),
            Increment(inc),
            AddressHigh(hi),
            Return,
        ]
        | [
            Expected(expected),
            Increment(inc),
            AddressV2(addr),
            AddressHigh(hi),
            Return,
        ] if addr.checked_add(1) == Some(hi)
            && hi != 255
            && inc != 255
            && expected != 255
            && inc != expected
            && ![addr, hi].contains(&inc)
            && ![addr, hi].contains(&expected) =>
        {
            Some(Helper::Address([addr, inc, expected]))
        }
        [Last(p), Return] => Some(Helper::Warp(p)),
        [Call, Guard(p), Ready(addr, exp), Label, Retry(a, e), Return] if addr == a && exp == e => {
            Some(Helper::Begin(p, addr, exp))
        }
        [Call, Guard(p), Barrier, ExitKilled, Add(addr, inc), Return] => {
            Some(Helper::End(p, addr, inc))
        }
        _ => None,
    }
}

pub(crate) fn classify(functions: &mut [Function], rows: &[Instruction]) -> i32 {
    let mut address = None;
    let mut warps = HashMap::new();
    let mut callers = Vec::new();
    let mut start = 0;
    for (i, f) in functions.iter_mut().enumerate() {
        f.result = 0;
        let end = f.end as usize;
        let helper = identify(&rows[start..end]);
        start = end;
        match helper {
            Some(Helper::Address(regs)) if f.main == 0 && address.is_none() => {
                f.result = UNUSED;
                address = Some(regs);
            }
            Some(Helper::Warp(p)) => {
                warps.insert(f.address, p);
            }
            Some(h @ (Helper::Begin(..) | Helper::End(..)))
                if f.main == 0 && f.generated == 0 && f.first_call != 0 =>
            {
                callers.push((i, h));
            }
            _ => {}
        }
    }
    let Some([addr, inc, exp]) = address else {
        return 0;
    };
    for (i, h) in callers {
        let f = &mut functions[i];
        let Some(&pred) = warps.get(&f.target) else {
            continue;
        };
        f.result = match h {
            Helper::Begin(p, a, e) if (p, a, e) == (pred, addr, exp) => BEGIN,
            Helper::End(p, a, n) if (p, a, n) == (pred, addr, inc) => END,
            _ => 0,
        };
    }
    1
}

/// Classify one Maxwell program. Function ends are cumulative offsets into
/// the row buffer. Return 1 if an address helper was found, 0 otherwise,
/// or -1 with no writes for an invalid batch.
///
/// # Safety
/// Both buffers must be pinned, aligned, initialized and disjoint for this
/// call, with the indicated element counts. Functions are exclusively owned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_match_functions(
    functions: *mut Function,
    count: i32,
    function_size: i32,
    rows: *const Instruction,
    len: i32,
    row_size: i32,
) -> i32 {
    if count <= 0
        || len < 0
        || function_size as usize != size_of::<Function>()
        || row_size as usize != size_of::<Instruction>()
        || functions.is_null()
        || rows.is_null()
    {
        return -1;
    }
    // SAFETY: the bridge pins the two distinct spans across this call.
    let functions = unsafe { std::slice::from_raw_parts_mut(functions, count as usize) };
    let rows = unsafe { std::slice::from_raw_parts(rows, len as usize) };
    let mut previous = 0;
    for f in functions.iter() {
        if f.end < previous || f.end > len || f.main > 1 || f.generated > 1 || f.first_call > 1 {
            return -1;
        }
        previous = f.end;
    }
    if previous != len
        || rows
            .iter()
            .any(|op| op.label > 1 || op.props & PD_MASK > 5 << 7)
    {
        return -1;
    }
    classify(functions, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(functions: &mut [Function], rows: &[Instruction]) -> i32 {
        // SAFETY: both slices are disjoint, aligned and live across the call.
        unsafe {
            feo_ryu_match_functions(
                functions.as_mut_ptr(),
                functions.len() as i32,
                size_of::<Function>() as i32,
                rows.as_ptr(),
                rows.len() as i32,
                size_of::<Instruction>() as i32,
            )
        }
    }

    // Synthetic Maxwell opcodes checked against the pinned FunctionMatch.
    // Interleave callers and callees, rotate all four argument registers,
    // and alternate the ISCADD and BFI get-address idioms.
    fn program(seed: u64) -> ([Function; 5], Vec<Instruction>) {
        let addr = 70 + seed % 160;
        let inc = 35 + seed % 30;
        let expected = 235 + seed % 20;
        let pred = seed % 7;
        let mut rows = Vec::new();
        let mut functions = [Function::default(); 5];
        let mut add = |index: usize, address: u64, target: u64, ops: &[(u8, u16, u64)]| {
            let mut pc = address;
            for &(name, props, raw) in ops {
                let label = u8::from(name == 0);
                rows.push(Instruction {
                    address: pc,
                    name,
                    props,
                    raw,
                    label,
                });
                if label == 0 {
                    pc += 8;
                }
            }
            functions[index] = Function {
                address,
                target,
                end: rows.len() as i32,
                main: u8::from(index == 0),
                first_call: u8::from(target != 0),
                ..Default::default()
            };
        };
        let ret = (RET, 0x4000, 0xe32000000007000f);
        let guard = (RET, 0x4000, 0xe32000000008000f | pred << 16);
        let load = (LDG, 0x0005, 0xeed4600000070001 | addr << 8);
        let shift = (SHR, 0x0025, 0x3828008001070102);
        let compare = (ISETP, 0x0c8c, 0x5b64038000070227 | expected << 20);

        add(0, 0, 0, &[]);
        add(
            1,
            0x1000,
            0x3000,
            &[
                (CAL, 0xc000, 0xe2600001ff800040),
                guard,
                load,
                shift,
                compare,
                (RET, 0x4000, 0xe32000000004000f),
                (0, 0, 0),
                load,
                shift,
                compare,
                (BRA, 0x4000, 0xe2400ffffe0c000f),
                ret,
            ],
        );

        let mut address = vec![
            (S2R, 0x0001, 0xf0c8000001c70001),
            (S2R, 0x0001, 0xf0c8000000f70002),
        ];
        let step = [
            (SHR, 0x0025, 0x3828008001070200 | expected),
            (LOP32I, 0x0005, 0x0400000fe0070203),
            (IADD32I, 0x0005, 0x1c00000020070300 | inc),
        ];
        let mask = (LOP32I, 0x0005, 0x040000000ff70204);
        let low = (ISCADD, 0x0005, 0x4c18810019470600 | addr);
        if seed & 1 == 0 {
            address.extend([
                mask,
                (LOP32I, 0x0005, 0x040000000ff70105),
                (ISCADD, 0x000d, 0x5c18040000470506),
                low,
            ]);
            address.extend(step);
        } else {
            address.extend(step);
            address.extend([mask, (BFI, 0x0065, 0x36f0020080870106), low]);
        }
        address.extend([(IADD, 0x0005, 0x4c1008001957ff00 | (addr + 1)), ret]);
        add(2, 0x2000, 0, &address);
        add(
            3,
            0x3000,
            0,
            &[
                (S2R, 0x0001, 0xf0c8000001370001),
                (S2R, 0x0001, 0xf0c8000000070002),
                (LOP, 0x010d, 0x5c4707000017ff03),
                (ISETP, 0x0c8c, 0x5b6a03800ff70337),
                (VOTE, 0x0a81, 0x50d9e30000070004),
                (FLO, 0x0009, 0x5c30000000470005),
                (ISETP, 0x0c8c, 0x5b64038000270507 | pred << 3),
                ret,
            ],
        );
        add(
            4,
            0x4000,
            0x3000,
            &[
                (CAL, 0xc000, 0xe2600ffeff800040),
                guard,
                (MEMBAR, 0x0000, 0xef98000000070300),
                (S2R, 0x0001, 0xf0c8000001370001),
                (ISETP, 0x0c8c, 0x5b6a03800ff70107),
                (RET, 0x4000, 0xe32000000000000f),
                (S2R, 0x0001, 0xf0c8000000070002),
                (VOTE, 0x0a81, 0x50d8e38000070003),
                (FLO, 0x0009, 0x5c30000000370004),
                (ISETP, 0x0c8c, 0x5b6403800027040f),
                (POPC, 0x0009, 0x5c08000000370005),
                (XMAD, 0x004d, 0x5b007f8000570006 | inc << 8),
                (XMAD, 0x004d, 0x5b007fa800570007 | inc << 8),
                (XMAD, 0x004d, 0x5b30031800770008 | inc << 8),
                (RED, 0x0014, 0xebf9000000010008 | addr << 8),
                ret,
            ],
        );
        (functions, rows)
    }

    #[test]
    fn interlock_registers_and_dependencies() {
        for seed in 0..256 {
            let (mut functions, mut rows) = program(seed);
            assert_eq!(run(&mut functions, &rows), 1);
            assert_eq!(functions.map(|f| f.result), [0, BEGIN, UNUSED, 0, END]);

            // Only the begin helper branches to the loop header.
            rows[10].raw ^= 1 << 20;
            assert_eq!(run(&mut functions, &rows), 1);
            assert_eq!(functions.map(|f| f.result), [0, 0, UNUSED, 0, END]);
            rows[10].raw ^= 1 << 20;

            // A mismatched increment in just one XMAD breaks FSI end.
            let last = rows.len();
            rows[last - 3].raw ^= 1 << 8;
            assert_eq!(run(&mut functions, &rows), 1);
            assert_eq!(functions.map(|f| f.result), [0, BEGIN, UNUSED, 0, 0]);

            // The selected high register must immediately follow the low one.
            rows[functions[2].end as usize - 2].raw ^= 1;
            assert_eq!(run(&mut functions, &rows), 0);
            assert_eq!(functions.map(|f| f.result), [0; 5]);
        }
    }

    #[test]
    fn call_and_definition_requirements() {
        let (mut functions, mut rows) = program(0);
        functions[1].target = 0xffff;
        functions[4].generated = 1;
        assert_eq!(run(&mut functions, &rows), 1);
        assert_eq!(functions.map(|f| f.result), [0, 0, UNUSED, 0, 0]);
        functions[1].target = 0x3000;
        functions[4].generated = 0;
        functions[4].first_call = 0;
        assert_eq!(run(&mut functions, &rows), 1);
        assert_eq!(functions.map(|f| f.result), [0, BEGIN, UNUSED, 0, 0]);
        functions[4].first_call = 1;
        // Lose the second result of VOTE in the warp helper.
        rows[functions[2].end as usize + 4].props &= !PD_MASK;
        assert_eq!(run(&mut functions, &rows), 1);
        assert_eq!(functions.map(|f| f.result), [0, 0, UNUSED, 0, 0]);
    }

    #[test]
    fn end_allows_shared_or_repeated_vote_and_population() {
        let (mut functions, mut rows) = program(0);
        let start = functions[3].end as usize;
        // Expand both shared VOTEs and the shared POPC. Register
        // overwrites must leave the earlier FLO and XMAD uses intact.
        let vote = rows[start + 7];
        let popc = rows[start + 10];
        rows.splice(start + 12..start + 12, [vote, popc]);
        rows.insert(start + 10, vote);
        functions[4].end += 3;
        assert_eq!(rows.len() - start, MAX_NODES);
        assert_eq!(run(&mut functions, &rows), 1);
        assert_eq!(functions[4].result, END);
        rows.push(vote);
        functions[4].end += 1;
        assert_eq!(run(&mut functions, &rows), 1);
        assert_eq!(functions[4].result, 0);
    }

    #[test]
    fn invalid_batches_preserve_outputs() {
        assert_eq!((size_of::<Function>(), size_of::<Instruction>()), (24, 24));
        let (mut f, mut rows) = program(1);
        f[0].result = 73;
        for (fs, rs) in [(23, 24), (24, 20)] {
            // SAFETY: only the reported strides differ. Both buffers are
            // valid for their full lengths, even if validation regresses.
            let rc = unsafe {
                feo_ryu_match_functions(f.as_mut_ptr(), 5, fs, rows.as_ptr(), rows.len() as i32, rs)
            };
            assert_eq!(rc, -1);
        }
        assert_eq!(run(&mut f, &rows[..rows.len() - 1]), -1);
        assert_eq!(run(&mut f[..0], &rows), -1);
        f[2].end = -1;
        assert_eq!(run(&mut f, &rows), -1);
        f[2].end = f[1].end;
        rows[1].props |= PD_MASK;
        assert_eq!(run(&mut f, &rows), -1);
        assert_eq!(f[0].result, 73);
    }
}
