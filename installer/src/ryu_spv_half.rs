// SPDX-License-Identifier: MIT
//! Lower the packed FP16 methods after the compound operation adapter and
//! before selecting the final SPIR-V grammar. The managed side owns AST nodes
//! and SPIR-V object handles. Rust chooses and orders all emitted operations.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const FILE: &str =
    "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/CodeGen/Spirv/Instructions.cs";
const PIN: &str = "1abbb95fefb47e7f763f931cc0c79162d27e242fe442121fa51bfef603b42870";

const BRIDGE: &str = r#"        // Reuse the eight-byte Step ABI of the static operation templates.
        [System.Runtime.CompilerServices.InlineArray(40)]
        private struct HalfSteps { private Step _first; }
        [System.Runtime.CompilerServices.InlineArray(43)]
        private struct HalfValues { private SpvInstruction _first; }

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_half")]
        private static extern int PlanHalf(uint kind, int flags, uint tags, uint a, uint b, uint c,
            ref HalfSteps steps, int bytes);

        private static uint HalfData(IAstNode node, int index, ref uint tags)
        {
            if (node is not AstOperand operand) return 0;
            if (operand.Type == OperandType.Constant) tags |= 1u << index;
            if (operand.Type == OperandType.ConstantBuffer) tags |= 8u << index;
            return unchecked((uint)operand.Value);
        }

        private static OperationResult GenerateHalf2(CodeGenContext context, AstOperation operation, uint kind, int inputs)
        {
            context.AddCapability(Capability.Float16);
            HalfValues values = default;
            values[1] = context.TypeFloat(16);
            values[2] = context.TypeVector(values[1], 2);
            int flags = ((AstOperand)operation.GetSource(inputs)).Value;
            IAstNode a = operation.GetSource(0), b = operation.GetSource(1);
            uint tags = ReferenceEquals(a, b) ? 64u : 0;
            if (operation.ForcePrecise) tags |= 128;
            if (context.HostCapabilities.ReducedPrecision) tags |= 256;
            uint x = HalfData(a, 0, ref tags), y = HalfData(b, 1, ref tags);
            uint z = inputs == 3 ? HalfData(operation.GetSource(2), 2, ref tags) : 0;
            HalfSteps steps = default;
            int plan = PlanHalf(kind, flags, tags, x, y, z, ref steps, System.Runtime.CompilerServices.Unsafe.SizeOf<HalfSteps>());
            if (plan < 0) throw new InvalidOperationException("SPIR-V half2 plan ABI mismatch");

            // Values are local because resolving a source can recursively emit another plan.
            for (int i = 0; i < (plan >> 8); i++)
            {
                Step s = steps[i];
                int dst = i + 3;
                switch (s.Op)
                {
                    case -1: values[dst] = context.GetU32(operation.GetSource(s.A)); break;
                    case -2: values[dst] = context.Get(AggregateType.Bool, operation.GetSource(2)); break;
                    case -3: values[dst] = context.TypeVector(context.TypeBool(), 2); break;
                    case -4:
                        context.AddCapability(Capability.Int16);
                        values[dst] = context.TypeInt(16, 0);
                        break;
                    case -5: values[dst] = context.TypeVector(values[s.A], 2); break;
                    case -6:
                        values[dst] = context.ConstantComposite(values[s.A], context.Constant(values[s.B], (uint)s.Data),
                            context.Constant(values[s.B], (uint)s.C | ((uint)s.D << 8)));
                        break;
                    case -7:
                        uint packed = s.Data | ((uint)s.C << 16) | ((uint)s.D << 24);
                        values[dst] = context.Bitcast(values[2], context.Constant(context.TypeU32(), packed));
                        break;
                    case -8: values[dst] = context.VectorShuffle(values[2], values[s.A], values[s.B], (int)s.C, (int)s.D); break;
                    case -9: context.Decorate(values[s.A], Decoration.NoContraction); break;
                    default:
                        values[dst] = context.EmitSelected((Op)s.Op, s.Data >> 8, values[s.Data & 255],
                            s.B == 0 ? 1 : s.C == 0 ? 2 : 3, values[s.A], values[s.B], values[s.C], null);
                        break;
                }
            }
            return new OperationResult(AggregateType.U32, context.Bitcast(context.TypeU32(), values[plan & 255]));
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join(FILE);
    let mut source = pinned(&path, PIN)?;
    let start = source
        .find("        // Packed native FP16")
        .context("Missing packed FP16 handlers")?;
    let end = source
        .find("        private static void MarkNonUniform(")
        .context("Missing FP16 handler boundary")?;
    ensure!(start < end, "Unexpected FP16 handler order");
    source.replace_range(start..end, BRIDGE);
    for (kind, (name, inputs)) in [("Add", 2), ("Mul", 2), ("Fma", 3), ("MinMax", 3)]
        .into_iter()
        .enumerate()
    {
        let call = format!("GenerateHalf2{name}(context, operation)");
        ensure!(
            source.matches(&call).count() == 1,
            "Missing Half2{name} dispatch"
        );
        source = source.replace(
            &call,
            &format!("GenerateHalf2(context, operation, {kind}, {inputs})"),
        );
    }
    fs::write(path, source)?;
    Ok(())
}
