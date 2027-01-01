// SPDX-License-Identifier: MIT
//! Move shader IR operand encoding and FP64 lowering to Rust after the
//! adapters pinning Operand and Operation. Apply before ryu_ir_traits.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const ROOT: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader";

const LOWER: &str = r#"        public void TurnDoubleIntoFloat() => Inst = Inst.SinglePrecision();
    }
}
"#;

// Both exports are bounded, allocation-free leaves. The managed constructors
// retain ownership of references and the original range exception.
const ENCODERS: &str = r#"        [DllImport("feo_ryu"), SuppressGCTransition]
        private static extern long feo_ryu_ir_register(int index, RegisterType type, int fold);
        [DllImport("feo_ryu"), SuppressGCTransition]
        private static extern long feo_ryu_ir_cbuf(int slot, int offset);

        public Operand(Register reg) : this(reg, false) { }

        internal Operand(Register reg, bool fold) : this()
        {
            long encoded = feo_ryu_ir_register(reg.Index, reg.Type, fold ? 1 : 0);
            Type = (OperandType)(encoded >> 32);
            Value = unchecked((int)encoded);
        }

        public Operand(int slot, int offset) : this()
        {
            long encoded = feo_ryu_ir_cbuf(slot, offset);
            if (encoded < 0)
            {
                throw new ArgumentOutOfRangeException(nameof(offset), $"Constant buffer operand c{slot}[word {offset}] does not fit its packing.");
            }
            Type = OperandType.ConstantBuffer;
            Value = unchecked((int)encoded);
        }

"#;

const READ: &str = r#"        public static Operand Register(Register reg) => new Operand(reg, fold: true);

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join(ROOT);
    for (path, digest) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/OperandType.cs",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
        (
            "IntermediateRepresentation/IrConsts.cs",
            "57dbca01e0d4e81d23d3ce398ff90c79fb1548afad5c23a5c4cac55f4d56517e",
        ),
        (
            "Decoders/Register.cs",
            "1ff9671962b678dd12a83e41bd323986bf1164b493c82d2acec7ac63edd8479d",
        ),
        (
            "Decoders/RegisterType.cs",
            "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
        ),
        (
            "Decoders/RegisterConsts.cs",
            "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
        ),
    ] {
        pinned(&shader.join(path), digest)?;
    }

    let ir = shader.join("IntermediateRepresentation");
    let operation = ir.join("Operation.cs");
    let operand = ir.join("Operand.cs");
    let helper = ir.join("OperandHelper.cs");
    let op = pinned(
        &operation,
        "617bfa8518eed8fc956d8580c27963555eb216897fa81ea3899a85f634b6d1fd",
    )?;
    let data = pinned(
        &operand,
        "b9a82b4d57695b7e19d85dc4a119878ceabe7e997e4d54848ad90024bf914507",
    )?;
    let factory = pinned(
        &helper,
        "402820e7847382e56c7f609fe78529dd69a0e8ac002a984f0aeec92cf22cff50",
    )?;
    let (operations, _) = op
        .split_once("        public void TurnDoubleIntoFloat(")
        .context("Missing shader precision lowering")?;
    let constructors = data
        .find("        public Operand(Register reg)")
        .context("Missing shader register constructor")?;
    let getters = data
        .find("        public int GetCbufSlot()")
        .context("Missing shader operand accessors")?;
    let register = factory
        .find("        public static Operand Register(Register reg)")
        .context("Missing shader register helper")?;
    let undef = factory
        .find("        public static Operand Undef()")
        .context("Missing shader undefined operand helper")?;
    let mut data = data;
    let mut factory = factory;
    data.replace_range(constructors..getters, ENCODERS);
    data.insert_str(0, "using System.Runtime.InteropServices;\n");
    factory.replace_range(register..undef, READ);
    fs::write(operation, format!("{operations}{LOWER}"))?;
    fs::write(operand, data)?;
    fs::write(helper, factory)?;
    Ok(())
}
