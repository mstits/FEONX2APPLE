// SPDX-License-Identifier: MIT
//! Finish the pinned ray driver after ryu_ray_control and ryu_ray_hit.
//! Managed code owns immutable records and IR identity. Rust validates
//! snapshots, computes layout and schedules both dispatch groups together.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const PROGRAM: &str = r#"            var functions = entries?.ToArray() ?? [];
            var ranges = modules?.ToArray() ?? [];
            var logical = logicalMoves?.ToArray();
            var rodata = rodataMoves?.ToArray() ?? [];
            Span<int> layout = stackalloc int[] { coreOffset, descriptorOffset, nativeStackBytes, rodataTargetCount, 0 };
            IntPtr error = Validate(ref layout[0], ref Data(functions), functions.Length, ref Data(ranges), ranges.Length,
                ref Data(logical), logical?.Length ?? -1, ref Data(rodata), rodata.Length);
            if (error != IntPtr.Zero) throw new ArgumentException(Marshal.PtrToStringUTF8(error));

            Entries = Array.AsReadOnly(functions);
            Modules = Array.AsReadOnly(ranges);
            LogicalMoves = new ReadOnlyDictionary<ulong, RayTracingLogicalMove>(logical.ToDictionary(x => x.Address));
            RodataMoves = new ReadOnlyDictionary<ulong, RayTracingRodataMove>(rodata.ToDictionary(x => x.Address));
            CoreOffset = coreOffset;
            DescriptorOffset = descriptorOffset;
            RodataTargetCount = rodataTargetCount;
            RodataBase = layout[0];
            ParameterWords = layout[1];
            ContinuationBytes = layout[2];
            NativeStackBytes = layout[3];
            LocalMemoryBytes = layout[4];
        }

        // Pin raw sequential records, including the bool in RayTracingRodataMove.
        private static ref byte Data<T>(T[] array) where T : unmanaged =>
            ref MemoryMarshal.GetReference(MemoryMarshal.AsBytes(array.AsSpan()));

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_program")]
        private static extern IntPtr Validate(ref int layout, ref byte entries, int entryCount,
            ref byte modules, int moduleCount, ref byte logical, int logicalCount, ref byte rodata, int rodataCount);
    }
}
"#;

const READS: &str = r#"        readonly record struct Input(int Kind, int Value = 0, int Left = -1, int Right = -1);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_inputs")]
        static extern IntPtr Analyze(ref int config, ref Input data, int length, int reads, out uint slots);

        public void RecordInputs(ulong address, Operation[] code, RayTracingProgram program)
        {
            var module = program.Modules.Single(m => address >= m.Address && address - m.Address < (ulong)m.Length);
            Span<int> config = stackalloc int[] {
                _resources.GetConstantBufferBinding(3), _resources.GetConstantBufferBinding(0),
                program.CoreOffset, program.DescriptorOffset, program.RodataBase, program.RodataTargetCount
            };
            List<Input> data = [];
            Dictionary<Operand, int> ids = new();
            List<Operand> values = [];
            int Id(Operand value)
            {
                if (ids.TryAdd(value, values.Count)) values.Add(value);
                return ids[value];
            }
            foreach (Operation op in code)
            {
                for (int i = 0; i < op.SourcesCount; i++)
                    if (op.GetSource(i) is { Type: OperandType.ConstantBuffer } source) data.Add(new(0, source.Value));
                if (op is not { Inst: Instruction.Load, StorageKind: StorageKind.ConstantBuffer }) continue;
                data.Add(op.SourcesCount == 4 && op.GetSource(0).Type == OperandType.Constant
                    ? new(1, op.GetSource(0).Value, Id(op.GetSource(2)), Id(op.GetSource(3))) : new(-1));
            }
            int reads = data.Count;
            // Follow only load-index definitions. Identity numbering handles cycles.
            for (int i = 0; i < values.Count; i++)
            {
                Operand value = values[i];
                Operation op = value.Type == OperandType.LocalVariable ? value.AsgOp as Operation : null;
                data.Add(new((int)value.Type, op == null ? value.Value : (int)op.Inst,
                    op?.SourcesCount > 0 ? Id(op.GetSource(0)) : -1, op?.SourcesCount > 1 ? Id(op.GetSource(1)) : -1));
            }
            IntPtr error = Analyze(ref config[0], ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(data)),
                data.Count, reads, out uint slots);
            for (; slots != 0; slots &= slots - 1)
                _accelerationSlots[module.Address].Add(System.Numerics.BitOperations.TrailingZeroCount(slots));
            if (error != IntPtr.Zero) throw new InvalidOperationException(Marshal.PtrToStringUTF8(error));
        }

"#;

const DRIVER: &str = r#"        readonly record struct Entry(int Id, int Owner, int Stage, int Function);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_driver")]
        static extern int Schedule(ref int parameters, ref Entry entries, int count, out IntPtr result);
        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_release")]
        static extern void Release(IntPtr result, int words);

        public static Operation[] Emit(RayTracingProgram program, RayTracingResources resources, DecodedProgram decoded)
        {
            Entry[] entries = new Entry[program.Entries.Count];
            for (int i = 0; i < entries.Length; i++)
            {
                var e = program.Entries[i];
                entries[i] = new(e.LogicalId, e.OwnerId, (int)e.Stage, decoded.GetFunctionByAddress(e.Address).Id);
            }
            Span<int> config = stackalloc int[] {
                resources.Registers, resources.Hit, resources.Fault, program.CoreOffset, NativeFunctionState.Words,
                program.LocalMemoryBias + program.LocalMemoryBytes, program.LocalMemoryBias + program.ContinuationBytes
            };
            int length = Schedule(ref config[0], ref entries[0], entries.Length, out IntPtr ptr);
            if (length < 2) throw new InvalidOperationException("Invalid ray scheduler plan.");
"#;

const TRANSFER: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_transfer")]
        static extern int CheckTransfer(ref Event item, int anyHit, out ulong target);

        static int Flags(InstOp op) => (!op.IsAmpere || op.Name == InstName.Invalid ? 1 : 0) |
            ((op.Props & InstProps.Bra) != 0 ? 2 : 0);

        static ulong Transfer(InstOp op, int kind, bool anyHit = false, int flags = 0)
        {
            Event item = new(kind, flags, op.Address, op.RawOpCode, op.RawOpCodeHi);
            Check(CheckTransfer(ref item, anyHit ? 1 : 0, out ulong target));
            return target;
        }

        public static void ValidateCall(InstOp instruction) => Transfer(instruction, 1);
        public static void ValidateReturn(InstOp instruction, bool anyHit = false) => Transfer(instruction, 2, anyHit);
        public static ulong DirectTarget(InstOp instruction) => Transfer(instruction, 3);

        public static void ValidateInstruction(InstOp instruction, bool anyHit = false)
        {
            int flags = Flags(instruction);
            if (flags != 0 || new AmpereOp(instruction).Opcode is AmpereOpcodes.Call or AmpereOpcodes.Ret or
                AmpereOpcodes.Bra or 0x355 or 0x356 or 0xf55 or 0xf56)
                Transfer(instruction, 0, anyHit, flags);
        }

"#;

pub fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, digest) in [
        (
            "Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "Operand.cs",
            "b9a82b4d57695b7e19d85dc4a119878ceabe7e997e4d54848ad90024bf914507",
        ),
        (
            "OperandType.cs",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
    ] {
        pinned(
            &shader.join("IntermediateRepresentation").join(name),
            digest,
        )?;
    }
    let program = shader.join("Translation/RayTracingProgram.cs");
    let source = pinned(
        &program,
        "03d2a7c7253c7c7e7d4ba363f5d7ac3423cdd8b15181d3555943c4b0ae06925c",
    )?;
    let (prefix, _) = source
        .split_once("            if (coreOffset < 0")
        .context("Missing RT program layout")?;
    let driver = shader.join("Translation/RayTracingDriver.cs");
    let mut code = pinned(
        &driver,
        "a6c5214974e1c84142adddd4aa417409b754de87db2ab7d71dc206ccfef11a3b",
    )?;
    for (start, end, replacement) in [
        (
            "        private static uint? Constant(",
            "        public IReadOnlyDictionary<ulong, int[]> GetAccelerationSlots()",
            READS,
        ),
        (
            "        readonly record struct Entry(",
            "            int[] data;",
            DRIVER,
        ),
    ] {
        let first = code.find(start).context("Missing RT driver section")?;
        let length = code[first..]
            .find(end)
            .context("Missing RT driver boundary")?;
        code.replace_range(first..first + length, replacement);
    }
    let flow = shader.join("Translation/RayTracingControlFlow.cs");
    let mut checks = pinned(
        &flow,
        "5a1a7341015a536e8f46ea013e58d4cddd874532c813c172652ebf5e0991db0f",
    )?;
    for (start, end, replacement) in [
        (
            "        private static bool UnconditionalSecondary(",
            "        readonly record struct Event(",
            TRANSFER,
        ),
        (
            "                        int flags = (!op.IsAmpere",
            "                        events.Add(new(4,",
            "                        int flags = Flags(op);\n",
        ),
        (
            "            int error = CheckProgram(",
            "            if (error != 0)",
            r#"            Check(CheckProgram(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(events)), events.Count));
        }

        static void Check(int error)
        {
"#,
        ),
    ] {
        let first = checks
            .find(start)
            .context("Missing RT control-flow section")?;
        let length = checks[first..]
            .find(end)
            .context("Missing RT control-flow boundary")?;
        checks.replace_range(first..first + length, replacement);
    }
    fs::write(flow, checks)?;
    fs::write(
        program,
        format!("using System.Runtime.InteropServices;\n{prefix}{PROGRAM}"),
    )?;
    fs::write(driver, code)?;
    Ok(())
}
