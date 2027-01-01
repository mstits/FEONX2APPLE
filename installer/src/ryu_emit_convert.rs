//! Replace the Maxwell conversion, predicate and video emitters with a
//! managed operand materializer. Ampere still calls the shared FP and P2R helpers.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"
        [System.Runtime.CompilerServices.InlineArray(64)]
        private struct ConversionValues
        {
            private Operand _first;
        }

        private static void EmitConversionPlan(EmitterContext context)
        {
            ReadOnlySpan<int> plan = context.Plan;
            if (plan.IsEmpty || (plan.Length & 1) != 0 || plan.Length > 128)
                throw new InvalidOperationException("Invalid Maxwell conversion plan");

            ConversionValues values = default;
            for (int i = 0; i < plan.Length; i += 2)
            {
                int op = plan[i], arg = plan[i + 1];
                int id = i >> 1;
                switch (op)
                {
                    case -1:
                        values[id] = Const(arg);
                        break;
                    case -2:
                        values[id] = Register(arg & 255, (RegisterType)(arg >> 8));
                        break;
                    case -3:
                        values[id] = Cbuf(arg >> 16, arg & 65535);
                        break;
                    case -4:
                        context.Copy(Register(arg & 255, (RegisterType)((arg >> 8) & 255)), values[arg >> 16]);
                        break;
                    case -5:
                        throw new ArgumentException($"Invalid floating point type \"{arg}\".");
                    case -6:
                        context.TranslatorContext.GpuAccessor.Log("Invalid I2I encoding.");
                        break;
                    case -7:
                        context.TranslatorContext.GpuAccessor.Log("Unimplemented 64-bits F2I.");
                        break;
                    default:
                        int count = op >> 24;
                        Operand[] sources = new Operand[count];
                        for (int j = 0; j < count; j++, arg >>= 8)
                            sources[j] = values[arg & 255];
                        Operand dest = values[id] = Local();
                        context.Add(new Operation((Instruction)(op & 0x3ffff), (op >> 20) & 1, dest, sources));
                        break;
                }
            }
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, hash) in [
        (
            "Decoders/InstTable.cs",
            "c7ce8221e232a12a1030ce75e3201e14599fbd8d831fa2a95c4929e1bf961d8e",
        ),
        (
            "Decoders/InstDecoders.cs",
            "cda2bfea0bfb6e4e76b42b9db3331ed558628d3dfab1babfe29594a4524b18a8",
        ),
        (
            "Decoders/RegisterType.cs",
            "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
        ),
        (
            "Decoders/RegisterConsts.cs",
            "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
    ] {
        crate::pinned(&shader.join(file), hash)?;
    }

    let instructions = shader.join("Instructions");
    let path = instructions.join("InstEmitConversion.cs");
    let source = crate::pinned(
        &path,
        "baa2d80b81846772ee0595c70ae44b6c0256752e35b06dc1b023add2a69ab3fb",
    )?;
    let others = [
        (
            "InstEmitVideoArithmetic.cs",
            "a2dc7d79d645b42da133552ebf9d44bb2989d05098fb3e222abe52d20b6e548a",
        ),
        (
            "InstEmitVideoMinMax.cs",
            "7e81865b226ac968a924ff6936846a5169a29c26df4c1f634ca2fdf249b3c87a",
        ),
        (
            "InstEmitPredicate.cs",
            "b7c0793484c997ef9e5324a6bec6651982a339d62666e48cfec238bb2dc57019",
        ),
    ];
    let pos = |marker: &str| {
        source
            .find(marker)
            .context("missing conversion emitter section")
    };
    let mut output = source[..pos("        public static void F2fR")?].to_owned();
    let mut link = |input: &str| {
        for decl in input
            .lines()
            .filter(|line| line.starts_with("        public static void "))
        {
            output.push_str(decl);
            output.push_str(" => EmitConversionPlan(context);\n");
        }
    };
    link(&source);
    let mut predicate = String::new();
    for (name, hash) in others {
        let file = crate::pinned(&instructions.join(name), hash)?;
        link(&file);
        if name == "InstEmitPredicate.cs" {
            predicate = file;
        }
    }
    output.push_str(BRIDGE);
    let start = predicate
        .find("        private static void EmitP2r")
        .context("missing predicate helper")?;
    let end = predicate
        .rfind("    }")
        .context("missing predicate class ending")?;
    output.push_str(&predicate[start..end]);
    output.push_str(
        &source[pos("        private static void EmitF2F")?
            ..pos("        private static void EmitI2I")?],
    );
    output.push_str(&source[pos("        private static void WriteFP")?..]);
    fs::write(path, output)?;
    for (name, _) in others {
        fs::remove_file(instructions.join(name))?;
    }
    Ok(())
}
