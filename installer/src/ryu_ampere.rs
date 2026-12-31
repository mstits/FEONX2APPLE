// SPDX-License-Identifier: MIT
//! Compile Ryujinx's sm_86 instruction registrations into a 12-bit lookup.
//! Adapted from InstEmitAmpere.cs (Ryujinx Team and Contributors, seedds).
//! Only the verified translator export is rewritten. The emitter methods and
//! their registration declarations remain in the pinned MIT-licensed sources.
use crate::pinned;
use anyhow::{Context, Result, bail, ensure};
use std::{fmt::Write, fs, path::Path};

const DIR: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Instructions";
const MAIN: &str = "InstEmitAmpere.cs";
const DIGEST: &str = "784f3b77f14f22fb6d78a34678de30072df409b3d31086f9f965dd6883805e2a";
const SLOTS: usize = 1 << 12;
const ALU_SLOTS: usize = 1 << 9;
// The low byte selects a managed delegate row. The flags answer all three
// operand queries without dereferencing a delegate or crossing an ABI.
const GUARD: u16 = 1 << 8;
const BANK: u16 = 1 << 9;
const GPR: u16 = 1 << 10;
const UR: u16 = 1 << 11;

struct Row<'a> {
    opcode: usize,
    alu: bool,
    name: &'a str,
    emitter: &'a str,
    props: &'a str,
    flags: u16,
}

fn opcode(main: &str, value: &str) -> Result<usize> {
    let value = if let Some(name) = value.strip_prefix("AmpereOpcodes.") {
        main.split_once(&format!("public const int {name} = "))
            .and_then(|(_, rest)| rest.split_once(';'))
            .context("Unknown Ampere instruction")?
            .0
    } else {
        value
    };
    Ok(usize::from_str_radix(
        value.strip_prefix("0x").context("Invalid Ampere opcode")?,
        16,
    )?)
}

// The pinned constructor contains two foreach lists of no-op registrations.
// All remaining calls are single-line declarations with optional named flags.
fn register<'a>(rows: &mut Vec<Row<'a>>, main: &str, source: &'a str, method: &str) -> Result<()> {
    let body = source
        .split_once(method)
        .and_then(|(_, rest)| rest.split_once("\n        }"))
        .context("Missing Ampere registration method")?
        .0;
    let mut codes = Vec::new();
    for line in body.lines().map(str::trim) {
        if let Some(list) = line.strip_prefix("foreach (int op in new[] { ") {
            for code in list
                .strip_suffix(" })")
                .context("Invalid Ampere list")?
                .split(", ")
            {
                codes.push(opcode(main, code)?);
            }
            continue;
        }
        let Some((kind @ ("X" | "x" | "alu"), args)) = line.split_once('(') else {
            continue;
        };
        let alu = kind == "alu";
        let mut args = args
            .strip_suffix(");")
            .context("Invalid Ampere row")?
            .split(", ");
        let code = args.next().context("Missing opcode")?;
        if code != "op" {
            ensure!(codes.is_empty(), "Unused Ampere opcode list");
            codes.push(opcode(main, code)?);
        }
        let name = args.next().context("Missing Ampere name")?;
        let emitter = args.next().context("Missing Ampere emitter")?;
        let props = if alu {
            "InstProps.None"
        } else {
            match args.next() {
                Some("N" | "InstProps.None") => "InstProps.None",
                Some("B") => "InstProps.Bra",
                Some("InstProps.Tex") => "InstProps.Tex",
                _ => bail!("Unexpected Ampere properties"),
            }
        };
        let mut guard = false;
        let mut writes = true;
        let mut uniform_rd = None;
        for arg in args {
            let (key, value) = arg.split_once(": ").context("Invalid Ampere flag")?;
            match key {
                "uniform" => guard = value.parse()?,
                "writesRd" => writes = value.parse()?,
                "uniformRd" if !alu => uniform_rd = Some(value.parse()?),
                _ => bail!("Unexpected Ampere flag {key}"),
            }
        }
        let mut flags = if guard { GUARD } else { 0 };
        if writes {
            flags |= if uniform_rd.unwrap_or(guard) { UR } else { GPR };
        }
        for opcode in codes.drain(..) {
            ensure!(
                if alu {
                    opcode < ALU_SLOTS
                } else {
                    (ALU_SLOTS..SLOTS).contains(&opcode)
                },
                "Unexpected Ampere opcode width"
            );
            rows.push(Row {
                opcode,
                alu,
                name,
                emitter,
                props,
                flags,
            });
        }
    }
    ensure!(codes.is_empty(), "Unused Ampere opcode list");
    Ok(())
}

// Exact entries override every ALU form. Within each kind, dictionary
// assignment was last-wins (in particular 0x9ab, NOP then ERRBAR).
fn dispatch(rows: &[Row<'_>]) -> [u16; SLOTS] {
    // An unknown instruction conservatively writes either register file.
    let mut slots = [GPR | UR; SLOTS];
    for alu in [true, false] {
        let step = if alu { ALU_SLOTS } else { SLOTS };
        for (index, row) in rows.iter().enumerate().filter(|(_, r)| r.alu == alu) {
            for op in (row.opcode..SLOTS).step_by(step) {
                let mut bits = (index + 1) as u16 | row.flags;
                if alu && bits & GUARD == 0 && matches!(op >> 9, 3 | 5) {
                    bits |= BANK;
                }
                slots[op] = bits;
            }
        }
    }
    // Direct LDC and ULDC reads are independent of the operand form.
    for op in [0xb82, 0xab9, 0xabb] {
        slots[op] |= BANK;
    }
    slots
}

fn render(dir: &Path, main: &str) -> Result<String> {
    let load =
        |suffix: &str, digest| pinned(&dir.join(format!("InstEmitAmpere{suffix}.cs")), digest);
    let alu = load(
        "Alu",
        "df389d17301069a9f7644698bab4c697cfb47673c2a2c495c6c587034b9c7867",
    )?;
    let mem = load(
        "Mem",
        "672e214a151deec2118d7dd206044e0a5d3586d778f30bd4b3605d84882d182a",
    )?;
    let tensor = load(
        "Tensor",
        "6d328735e7d35e282a103772331362215e0f1e43195e33778ed15e6d11acd63d",
    )?;
    let ttu = load(
        "Ttu",
        "904b73a4bc32e8ce6fb165eddb50935e0d13c94932cd7eea245e5e981777c840",
    )?;
    let mut rows = Vec::new();
    for (source, method) in [
        (main, "static AmpereTable()"),
        (&alu, "void RegisterAmpereAlu("),
        (&mem, "void RegisterAmpereMemory("),
        (&tensor, "void RegisterAmpereTensor("),
        (&tensor, "void RegisterAmpereHalfCompare("),
        (&mem, "void RegisterAmpereGeometry("),
        (&ttu, "void RegisterAmpereTtu("),
    ] {
        register(&mut rows, main, source, method)?;
    }
    ensure!(rows.len() == 192, "Unexpected Ampere registration count");
    let (prefix, rest) = main
        .split_once("    static class AmpereTable")
        .context("Missing Ampere table")?;
    let end = rest
        .find("    // An ALU source operand")
        .context("Missing Ampere operands")?;
    let mut out = prefix.to_owned();
    out.push_str(
        r#"    static class AmpereTable
    {
        internal readonly struct Row(InstName name, InstEmitter emitter, InstProps props)
        {
            public readonly InstName Name = name;
            public readonly InstEmitter Emitter = emitter;
            public readonly InstProps Props = props;
        }

        private static readonly Row[] Rows = InstEmit.AmpereRows();
        private static ReadOnlySpan<ushort> Index => [
"#,
    );
    for line in dispatch(&rows).chunks(32) {
        out.push_str("            ");
        for id in line {
            write!(out, "{id},")?;
        }
        out.push('\n');
    }
    // All exact registrations have a nonzero form. Preserve the original
    // 9-bit ALU fallback for callers supplying an out-of-range integer.
    writeln!(
        out,
        r#"        ];

        private static ushort Lookup(int op) => Index[(uint)op < 4096 ? op : op & 0x1ff];

        public static InstOp GetOp(ulong address, ulong lo, ulong hi)
        {{
            ref readonly Row row = ref Rows[Index[(int)(lo & 0xfff)] & 255];
            return new InstOp(address, lo, hi, row.Name, row.Emitter, row.Props);
        }}

        public static bool HasUniformGuard(int opcode) => (Lookup(opcode) & {GUARD}) != 0;
        public static bool ReadsConstantBank(AmpereOp x) => (Index[x.Opcode] & {BANK}) != 0;
        public static bool WritesRd(int opcode, bool uniform) => (Lookup(opcode) & (uniform ? {UR} : {GPR})) != 0;
    }}

    static partial class InstEmit
    {{
        internal static AmpereTable.Row[] AmpereRows() => [
            new(InstName.Invalid, AUnsupported, InstProps.None),"#
    )?;
    for row in rows {
        writeln!(
            out,
            "            new({}, {}, {}),",
            row.name, row.emitter, row.props
        )?;
    }
    out.push_str("        ];\n    }\n\n");
    out.push_str(&rest[end..]);
    Ok(out)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join(DIR);
    let path = dir.join(MAIN);
    fs::write(&path, render(&dir, &pinned(&path, DIGEST)?)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_overrides_alu_and_later_registration_wins() -> Result<()> {
        // Exercise both register files and every form, including ALU form
        // zero. Some exact registrations shadow a constant-buffer access.
        for seed in 0..256 {
            let code = seed * 2 + (seed & 1);
            let exact = ((1 + seed % 7) << 9) | code;
            let uniform = seed & 1 != 0;
            let input = format!(
                "register()\n        {{
                x({exact:#x}, InstName.Nop, ANop, N, writesRd: false);
                x({exact:#x}, InstName.Mov, AR2ur, N, uniformRd: true);
                alu({code:#x}, InstName.Mov, AMov, uniform: {uniform});
        }}"
            );
            let mut rows = Vec::new();
            register(&mut rows, "", &input, "register()")?;
            let slots = dispatch(&rows);
            for (op, &slot) in slots.iter().enumerate() {
                let mut expected = if op == exact {
                    2 | UR
                } else if op & 0x1ff != code {
                    GPR | UR
                } else if uniform {
                    3 | GUARD | UR
                } else if matches!(op >> 9, 3 | 5) {
                    3 | GPR | BANK
                } else {
                    3 | GPR
                };
                if matches!(op, 0xb82 | 0xab9 | 0xabb) {
                    expected |= BANK;
                }
                assert_eq!(slot, expected, "case {seed}, opcode {op:#x}");
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires the pinned Ryujinx sources"]
    fn pinned_ampere_table() -> Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine")
            .join(DIR);
        let main = pinned(&dir.join(MAIN), DIGEST)?;
        let generated = render(&dir, &main)?;
        let (index, delegates) = generated
            .split_once("Index => [")
            .unwrap()
            .1
            .split_once("];")
            .unwrap();
        let slots: Vec<u16> = index
            .split(',')
            .filter_map(|s| s.trim().parse().ok())
            .collect();
        let rows: Vec<_> = delegates
            .lines()
            .filter(|s| s.trim().starts_with("new(InstName."))
            .collect();
        assert_eq!((slots.len(), rows.len()), (SLOTS, 193));
        assert_eq!(slots.iter().filter(|&&v| v & 255 != 0).count(), 653);
        for (flag, count) in [(BANK, 107), (GUARD, 122), (GPR, 3890), (UR, 3559)] {
            assert_eq!(slots.iter().filter(|&&v| v & flag != 0).count(), count);
        }
        assert!(rows[0].contains("AUnsupported"));
        assert!(rows[(slots[0x9ab] & 255) as usize].contains("AErrbar"));
        assert!(!generated.contains("Dictionary<int, Entry>"));
        Ok(())
    }
}
