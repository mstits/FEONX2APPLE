// SPDX-License-Identifier: MIT
//! Compile the pinned Maxwell field declarations into plan words for the
//! Rust batch decoder. The emitter views carry types and offsets only.
//! Apply after the Maxwell CFG, matcher and lookup-table adapters.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, fmt::Write, fs, path::Path};

const PHYSICAL: u32 = 1 << 31;
const ROWS: usize = 295;

struct Field<'a> {
    ty: &'a str,
    name: &'a str,
    bytes: usize,
    pieces: Vec<u32>,
}

// Bits 0..5 select the source, 6..10 the width minus one, and 11..17
// the destination bit. A split selector contributes two pieces.
fn piece(source: u32, mask: u64) -> Result<u32> {
    let shift = mask.trailing_zeros();
    let width = mask.count_ones();
    ensure!(
        width > 0
            && shift + width <= 32
            && source + shift + width <= 64
            && mask >> shift == (1_u64 << width) - 1,
        "Invalid Maxwell extraction"
    );
    Ok((source + shift) | ((width - 1) << 6) | (shift << 11))
}

fn parse(line: &str) -> Result<Field<'_>> {
    let (decl, expr) = line
        .strip_prefix("public ")
        .and_then(|s| s.strip_suffix(';'))
        .and_then(|s| s.split_once(" => "))
        .context("Missing Maxwell property")?;
    let (ty, name) = decl
        .split_once(' ')
        .context("Missing Maxwell property name")?;
    let mut pieces = Vec::with_capacity(2);
    let mut bits = 1;
    match expr {
        "!P && Imm11 == 0 && SrcA != RegisterConsts.RegisterZeroIndex" => pieces.push(PHYSICAL),
        "(int)(_opcode >> 20)" => {
            pieces.push(piece(20, u32::MAX as u64)?);
            bits = 32;
        }
        _ if ty == "bool" => {
            let hex = expr
                .strip_prefix("(_opcode & 0x")
                .and_then(|s| s.strip_suffix(") != 0"))
                .context("Unknown Maxwell flag")?;
            let mask = u64::from_str_radix(hex, 16)?;
            ensure!(mask.is_power_of_two(), "Invalid Maxwell flag");
            pieces.push(piece(mask.trailing_zeros(), 1)?);
        }
        _ => {
            for term in expr.split(" | ") {
                let (_, tail) = term
                    .split_once("_opcode")
                    .context("Missing Maxwell bit source")?;
                let (src, hex) = tail.split_once(" & 0x").context("Missing Maxwell mask")?;
                let shift = if src.is_empty() {
                    0
                } else {
                    src.strip_prefix(" >> ")
                        .and_then(|s| s.strip_suffix(')'))
                        .context("Unknown Maxwell shift")?
                        .parse::<u32>()?
                };
                let mask = u64::from_str_radix(hex.trim_end_matches(')'), 16)?;
                pieces.push(piece(shift, mask)?);
                bits = bits.max(64 - mask.leading_zeros());
            }
        }
    }
    let bytes = match bits {
        1..=8 => 1,
        9..=16 => 2,
        _ => 4,
    };
    Ok(Field {
        ty,
        name,
        bytes,
        pieces,
    })
}

fn layout(out: &mut String, name: &str, body: &str) -> Result<Vec<u32>> {
    let mut fields = Vec::new();
    for line in body
        .lines()
        .map(str::trim)
        .filter(|s| s.starts_with("public "))
    {
        if !line.ends_with("=> _opcode = opcode;") {
            fields.push(parse(line)?);
        }
    }
    if fields.is_empty() {
        writeln!(
            out,
            "    [StructLayout(LayoutKind.Sequential, Size = 16)]\n    readonly struct Inst{name} {{ }}\n"
        )?;
        return Ok(vec![]);
    }

    // Store wide values first to naturally align each view. Only the
    // largest layouts need packed flags. The final two bytes hold the row ID.
    fields.sort_by_key(|f| (f.ty == "bool", std::cmp::Reverse(f.bytes)));
    let packed = fields.iter().map(|f| f.bytes).sum::<usize>() > 14;
    let mut bit = 0;
    let mut plan = Vec::new();
    writeln!(
        out,
        "    readonly struct Inst{name}(MaxwellFields fields)\n    {{"
    )?;
    for f in fields {
        let flag = packed && f.ty == "bool";
        let width = if flag { 1 } else { f.bytes * 8 };
        ensure!(bit + width <= 112, "Oversized Maxwell view {name}");
        let offset = bit / 8;
        let accessor = match (f.ty, f.bytes) {
            ("bool", _) if flag => format!("(fields.B{offset} & {}) != 0", 1 << (bit % 8)),
            ("bool", _) => format!("fields.B{offset} != 0"),
            ("int", 4) => format!("fields.I{offset}"),
            ("int", 2) => format!("fields.H{offset}"),
            ("int", 1) => format!("fields.B{offset}"),
            (ty, 1) => format!("({ty})fields.B{offset}"),
            (ty, 2) => format!("({ty})fields.H{offset}"),
            _ => anyhow::bail!("Unexpected Maxwell field width"),
        };
        writeln!(out, "        public {} {} => {accessor};", f.ty, f.name)?;
        plan.extend(f.pieces.into_iter().map(|p| p + ((bit as u32) << 11)));
        bit += width;
    }
    writeln!(out, "    }}\n")?;
    Ok(plan)
}

fn render(source: &str, table: &str) -> Result<String> {
    // InstConditional is also constructed directly by the predicate and
    // branch helpers. Keep it and the numeric enum declarations untouched.
    let at = source
        .find("    readonly struct InstAl2p")
        .context("Missing Maxwell declarations")?;
    let mut out = format!("using System.Runtime.InteropServices;\n{}", &source[..at]);
    out.push_str("    [StructLayout(LayoutKind.Explicit, Size = 16)]\n    readonly struct MaxwellFields\n    {\n");
    out.push_str("        [FieldOffset(0)] public readonly ulong AmpereHi;\n        [FieldOffset(14)] public readonly ushort Row;\n        public MaxwellFields(ulong high) { this = default; AmpereHi = high; }\n");
    for (ty, prefix, step) in [("byte", "B", 1), ("ushort", "H", 2), ("int", "I", 4)] {
        for i in (0..16).step_by(step) {
            writeln!(
                out,
                "        [FieldOffset({i})] public readonly {ty} {prefix}{i};"
            )?;
        }
    }
    out.push_str("    }\n\n");
    let mut plans = HashMap::new();
    for decl in source[at..].split("    readonly struct Inst").skip(1) {
        let (name, body) = decl.split_once('\n').context("Missing Maxwell view")?;
        let words = layout(&mut out, name, body)?;
        ensure!(
            plans.insert(name, words).is_none(),
            "Duplicate Maxwell view"
        );
    }
    ensure!(plans.len() == 291, "Unexpected Maxwell view count");
    let mut offsets = vec![0_u32; ROWS + 1];
    let mut data = Vec::new();
    let mut count = 0;
    for line in table
        .lines()
        .map(str::trim)
        .filter(|s| s.starts_with("new(InstName."))
    {
        ensure!(count < ROWS, "Unexpected Maxwell dispatch row");
        offsets[count] = (offsets.len() + data.len()) as u32;
        count += 1;
        if line == "new(InstName.Invalid, null)," {
            continue;
        }
        let (_, method) = line
            .split_once("InstEmit.")
            .context("Missing Maxwell emitter")?;
        let method = method
            .split([',', ')'])
            .next()
            .context("Missing Maxwell row")?;
        let view = match method {
            "TexsF16" => "Texs",
            "TldsF16" => "Tlds",
            "Tld4sF16" => "Tld4s",
            other => other,
        };
        data.extend_from_slice(
            plans
                .get(view)
                .with_context(|| format!("Missing Maxwell layout {view}"))?,
        );
    }
    ensure!(count == ROWS, "Missing Maxwell rows");
    offsets[ROWS] = (offsets.len() + data.len()) as u32;
    offsets.extend(data);
    out.push_str("    static class MaxwellLayout\n    {\n        internal static ReadOnlySpan<uint> Plan => [\n");
    for line in offsets.chunks(16) {
        out.push_str("            ");
        for word in line {
            write!(out, "{word}u,")?;
        }
        out.push('\n');
    }
    out.push_str("        ];\n    }\n}\n");
    Ok(out)
}

const DECL: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_maxwell_fields")]
        private static extern int MaxwellOperands(
            ref byte code, int bytes, ulong start, ref ushort slots, int slotCount,
            ref uint plan, int planLength, ref ulong graph, int graphLength,
            ref ulong output, int capacity);

"#;

const BATCH: &str = r#"            ReadOnlySpan<uint> plan = MaxwellLayout.Plan;
            Span<ulong> storage = stackalloc ulong[256];
            while (true)
            {
                int count = MaxwellOperands(ref MemoryMarshal.GetReference(code), code.Length, startAddress,
                    ref MemoryMarshal.GetReference(slots), slots.Length,
                    ref MemoryMarshal.GetReference(plan), plan.Length,
                    ref MemoryMarshal.GetReference(graph), graph.Length,
                    ref MemoryMarshal.GetReference(storage), storage.Length / 2);
                if (count < 0) throw new InvalidOperationException("Invalid Maxwell operand batch.");
                if (count <= storage.Length / 2) { storage = storage[..(count * 2)]; break; }
                storage = new ulong[checked(count * 2)];
            }
            var fields = MemoryMarshal.Cast<ulong, MaxwellFields>(storage);
            int fieldIndex = 0;
"#;

fn replace(src: &mut String, old: &str, new: &str) -> Result<()> {
    ensure!(
        src.matches(old).count() == 1,
        "Unexpected Maxwell adapter anchor {old}"
    );
    *src = src.replacen(old, new, 1);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let dec = dir.join("Decoders");
    let file = dec.join("InstDecoders.cs");
    let src = pinned(
        &file,
        "cda2bfea0bfb6e4e76b42b9db3331ed558628d3dfab1babfe29594a4524b18a8",
    )?;
    let table = dec.join("InstTable.cs");
    let mut rows = pinned(
        &table,
        "c7ce8221e232a12a1030ce75e3201e14599fbd8d831fa2a95c4929e1bf961d8e",
    )?;
    let op = dec.join("InstOp.cs");
    let mut inst = pinned(
        &op,
        "fbdc111a58fb7ebb48c430b28cdd54bc10e9243e057e26456713268ff7bca13e",
    )?;
    let decoder = dec.join("Decoder.cs");
    let mut bridge = pinned(
        &decoder,
        "637eaa802a01769829688570808b58f7e104d5ea8f32831624ae9c3e6a8ba9b4",
    )?;
    let context = dir.join("Translation/EmitterContext.cs");
    let mut emitter = pinned(
        &context,
        "f48bf1c6a568fd3f00f64dab95bffd214a2695b9f40e6203e67f63efd2403fcf",
    )?;
    let views = render(&src, &rows)?;
    replace(
        &mut rows,
        "Rows[Index[(int)(opCode >> (64 - 14))]]",
        "Rows[fields.Row]",
    )?;
    replace(
        &mut rows,
        "GetOp(ulong address, ulong opCode)",
        "GetOp(ulong address, ulong opCode, MaxwellFields fields)",
    )?;
    replace(
        &mut rows,
        "new InstOp(address, opCode, row.Name",
        "new InstOp(address, opCode, fields, row.Name",
    )?;
    replace(
        &mut inst,
        "public readonly ulong RawOpCodeHi;",
        "public readonly MaxwellFields Fields;\n        public ulong RawOpCodeHi => IsAmpere ? Fields.AmpereHi : 0;",
    )?;
    replace(
        &mut inst,
        "ulong rawOpCode, InstName name",
        "ulong rawOpCode, MaxwellFields fields, InstName name",
    )?;
    replace(&mut inst, "RawOpCodeHi = 0;", "Fields = fields;")?;
    replace(
        &mut inst,
        "RawOpCodeHi = rawOpCodeHi;",
        "Fields = new MaxwellFields(rawOpCodeHi);",
    )?;
    let start = "        public static DecodedProgram Decode(";
    replace(&mut bridge, start, &format!("{DECL}{start}"))?;
    let anchor = "            Context context = new(gpuAccessor);";
    replace(&mut bridge, anchor, &format!("{BATCH}{anchor}"))?;
    replace(
        &mut bridge,
        "InstTable.GetOp(pc, raw)",
        "InstTable.GetOp(pc, raw, fields[fieldIndex++])",
    )?;
    replace(
        &mut bridge,
        "if (pos != graph.Length)",
        "if (pos != graph.Length || fieldIndex != fields.Length)",
    )?;
    replace(
        &mut emitter,
        "Debug.Assert(Unsafe.SizeOf<T>() == sizeof(ulong));\n            ulong op = CurrOp.RawOpCode;\n            return Unsafe.As<ulong, T>(ref op);",
        "Debug.Assert(!CurrOp.IsAmpere);\n            return Unsafe.BitCast<MaxwellFields, T>(CurrOp.Fields);",
    )?;
    fs::write(file, views)?;
    fs::write(table, rows)?;
    fs::write(op, inst)?;
    fs::write(decoder, bridge)?;
    fs::write(context, emitter)?;
    Ok(())
}
