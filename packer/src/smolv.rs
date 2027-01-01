// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Adapted from SMOL-V by Aras Pranckevicius, 2016–2024, public domain
// (Unlicense, alternative B), https://github.com/aras-p/smol-v
// revision 6303e979b59153ee7007fd14e06d3fed8687b64c.
//! Standalone SMOL-V decoder for the Vulkan shader importer. Each request
//! and response is a little-endian byte count followed by one module. Only
//! publish complete responses, and flush before awaiting the next request.
use anyhow::{Context, Result, ensure};
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const SMOL_V: u32 = 0x534d_4f4c;
const SPIR_V: u32 = 0x0723_0203;
const SHUFFLE_COMPACT: u32 = 13;
const SHUFFLE: u32 = 79;
const DECORATE: u32 = 71;
const MEMBER_DECORATE: u32 = 72;
const OFFSET: u32 = 35;

#[derive(Clone, Copy)]
enum Ids {
    Neither,
    ResultOnly,
    TypeAndResult,
}

#[derive(Clone, Copy)]
struct Layout {
    ids: Ids,
    relative: u8,
    var_rest: bool,
}

const RAW: Layout = Layout {
    ids: Ids::Neither,
    relative: 0,
    var_rest: false,
};

// SMOL-V describes each known opcode by its leading IDs, the number of
// operands relative to the most recent result and the coding of the tail.
// These are format metadata, including reserved opcodes, not a SPIR-V grammar.
const fn layout(op: u32) -> Layout {
    use Ids::*;
    let (ids, relative, var_rest) = match op {
        0
        | 2
        | 4..=7
        | 10
        | 56
        | 63..=64
        | 74..=75
        | 218..=221
        | 228
        | 251..=257
        | 260
        | 280..=281
        | 287..=288
        | 297..=298
        | 301..=302
        | 317
        | 319 => return RAW,
        3 | 8 | 14..=17 | 39 | 71..=72 | 331..=332 => (Neither, 0, true),
        11 | 73 | 248 => (ResultOnly, 0, false),
        12 | 45 | 54 | 59 | 65 | 328 => (TypeAndResult, 0, true),
        13 | 78..=79 | 82 | 87..=88 | 91..=92 | 95 | 98 | 305..=306 | 309..=310 | 313 => {
            (TypeAndResult, 2, true)
        }
        19..=38 => (ResultOnly, 0, true),
        44 | 51 | 57 | 80 => (TypeAndResult, 9, false),
        61 | 77 | 81 | 123 | 333..=366 => (TypeAndResult, 1, true),
        62 | 246 | 329 => (Neither, 2, true),
        83
        | 100..=102
        | 104
        | 106..=107
        | 109..=122
        | 124
        | 126..=127
        | 154..=160
        | 168
        | 200
        | 204..=205
        | 316 => (TypeAndResult, 1, false),
        89..=90 | 93..=94 | 96..=97 | 307..=308 | 311..=312 | 314..=315 => (TypeAndResult, 3, true),
        99 | 250 => (Neither, 3, true),
        103 | 105 | 128..=152 | 161..=167 | 170..=191 | 194..=199 => (TypeAndResult, 2, false),
        169 | 202..=203 => (TypeAndResult, 3, false),
        201 => (TypeAndResult, 4, false),
        224 => (Neither, 3, false),
        225 => (Neither, 2, false),
        247 => (Neither, 1, true),
        249 => (Neither, 1, false),
        _ => (TypeAndResult, 0, false),
    };
    Layout {
        ids,
        relative,
        var_rest,
    }
}

// Version 0 ends at OpModuleProcessed, version 1 at OpGroupNonUniformQuadSwap.
// Beyond each version's last known opcode every operand is a literal word.
const V0_COUNT: usize = 331;
const LAYOUTS: [Layout; 367] = {
    let mut table = [RAW; 367];
    let mut i = 0;
    while i < table.len() {
        table[i] = layout(i as u32);
        i += 1;
    }
    table
};

// Common instructions trade places with rarely used opcodes below 16.
fn remap(op: u32) -> u32 {
    match op {
        0 => DECORATE,
        DECORATE => 0,
        1 => 61,
        61 => 1,
        2 => 62,
        62 => 2,
        3 => 65,
        65 => 3,
        4 => SHUFFLE,
        SHUFFLE => 4,
        7 => MEMBER_DECORATE,
        MEMBER_DECORATE => 7,
        8 => 248,
        248 => 8,
        9 => 59,
        59 => 9,
        10 => 133,
        133 => 10,
        11 => 129,
        129 => 11,
        14 => 32,
        32 => 14,
        15 => 127,
        127 => 15,
        _ => op,
    }
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }

    fn byte(&mut self) -> Option<u8> {
        let (&byte, tail) = self.0.split_first()?;
        self.0 = tail;
        Some(byte)
    }

    fn word(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn varint(&mut self) -> u32 {
        // Match smolv_ReadVarint: return the accumulated prefix at EOF.
        // The output extent bounds every instruction, even for missing bytes.
        let mut value = 0;
        let mut shift = 0;
        while let Some(byte) = self.byte() {
            value |= u32::from(byte & 127).wrapping_shl(shift);
            if byte < 128 {
                break;
            }
            shift += 7;
        }
        value
    }

    fn delta(&mut self) -> u32 {
        let bits = self.varint();
        (bits >> 1) ^ (bits & 1).wrapping_neg()
    }

    fn instruction(&mut self) -> (u32, u32) {
        let packed = self.varint();
        let op = remap(((packed >> 4) & 0xfff0) | (packed & 15));
        let length = ((packed >> 20) << 4) | ((packed >> 4) & 15);
        let base = match op {
            SHUFFLE | SHUFFLE_COMPACT => 5,
            DECORATE => 3,
            61 | 65 => 4,
            _ => 1,
        };
        (op, length + base)
    }
}

struct Output<'a> {
    bytes: &'a mut Vec<u8>,
    limit: usize,
}

impl Output<'_> {
    fn word(&mut self, value: u32) -> Option<()> {
        if self.bytes.len() >= self.limit {
            return None;
        }
        self.bytes.extend_from_slice(&value.to_le_bytes());
        Some(())
    }

    fn tail(&mut self, input: &mut Input<'_>, words: u32, varint: bool) -> Option<()> {
        let count = words as usize;
        if count > (self.limit - self.bytes.len()) / 4 {
            return None;
        }
        if varint {
            for _ in 0..count {
                self.bytes.extend_from_slice(&input.varint().to_le_bytes());
            }
        } else {
            self.bytes.extend_from_slice(input.take(count * 4)?);
        }
        Some(())
    }

    // One OpMemberDecorate header and target can describe a whole run.
    // Member indices and byte offsets each have a separate running total.
    fn members(&mut self, input: &mut Input<'_>, target: u32) -> Option<()> {
        let (mut index, mut offset) = (0u32, 0u32);
        for i in 0..input.byte()? {
            index = index.wrapping_add(input.varint());
            let decoration = input.varint();
            let len = match decoration {
                0 | 2..=5 => 4,
                29..=37 => 5,
                _ => input.varint().wrapping_add(4),
            };
            if i != 0 {
                self.word((len << 16) | MEMBER_DECORATE)?;
                self.word(target)?;
            }
            self.word(index)?;
            self.word(decoration)?;
            if decoration == OFFSET {
                offset = offset.wrapping_add(input.varint());
                self.word(offset)?;
            } else {
                self.tail(input, len.saturating_sub(4), true)?;
            }
        }
        Some(())
    }
}

fn decode(bytes: &[u8], output: &mut Vec<u8>) -> Option<()> {
    let mut input = Input(bytes);
    if input.word()? != SMOL_V {
        return None;
    }
    let version = input.word()?;
    let layouts = match version >> 24 {
        0 => &LAYOUTS[..V0_COUNT],
        1 => &LAYOUTS[..],
        _ => return None,
    };
    let spirv_version = version & 0x00ff_ffff;
    let metadata = input.take(12)?; // generator, bound and schema
    let limit = input.word()? as usize;
    if !(0x10000..=0x10600).contains(&spirv_version)
        || !(24..=MAX_BYTES).contains(&limit)
        || !limit.is_multiple_of(4)
    {
        return None;
    }
    output.clear();
    output.try_reserve(limit).ok()?;
    output.extend_from_slice(&SPIR_V.to_le_bytes());
    output.extend_from_slice(&spirv_version.to_le_bytes());
    output.extend_from_slice(metadata);
    let mut out = Output {
        bytes: output,
        limit,
    };
    let (mut result, mut target) = (0u32, 0u32);
    while !input.0.is_empty() {
        let (encoded, len) = input.instruction();
        let compact = encoded == SHUFFLE_COMPACT;
        let op = if compact { SHUFFLE } else { encoded };
        let spec = layouts.get(op as usize).copied().unwrap_or(RAW);
        out.word((len << 16) | op)?;
        let mut consumed = 1;
        if matches!(spec.ids, Ids::TypeAndResult) {
            out.word(input.varint())?;
            consumed += 1;
        }
        if !matches!(spec.ids, Ids::Neither) {
            result = result.wrapping_add(input.delta());
            out.word(result)?;
            consumed += 1;
        }
        if matches!(op, DECORATE | MEMBER_DECORATE) {
            target = target.wrapping_add(input.delta());
            out.word(target)?;
            if op == MEMBER_DECORATE {
                out.members(&mut input, target)?;
                continue;
            }
            consumed += 1;
        }
        let relative = u32::from(spec.relative).min(len.saturating_sub(consumed));
        for _ in 0..relative {
            out.word(result.wrapping_sub(input.delta()))?;
        }
        if compact && len <= 9 {
            let selectors = u32::from(input.byte()?);
            for i in 0..len - 5 {
                out.word((selectors >> (6 - 2 * i)) & 3)?;
            }
        } else {
            out.tail(
                &mut input,
                len.saturating_sub(consumed + relative),
                spec.var_rest,
            )?;
        }
    }
    (out.bytes.len() == limit).then_some(())
}

fn serve(mut reader: impl BufRead, mut writer: impl Write) -> Result<()> {
    // Reuse both allocations across every module in the archive.
    let mut encoded = Vec::new();
    let mut decoded = Vec::new();
    while !reader.fill_buf()?.is_empty() {
        let mut header = [0; 4];
        reader.read_exact(&mut header)?;
        let size = u32::from_le_bytes(header) as usize;
        ensure!(
            (24..=MAX_BYTES).contains(&size),
            "Invalid SMOL-V request size"
        );
        encoded.resize(size, 0);
        reader.read_exact(&mut encoded)?;
        decode(&encoded, &mut decoded).context("Invalid SMOL-V shader")?;
        writer.write_all(&(decoded.len() as u32).to_le_bytes())?;
        writer.write_all(&decoded)?;
        writer.flush()?;
    }
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Unexpected SMOL-V decoder arguments");
    serve(io::stdin().lock(), io::stdout().lock())
}
