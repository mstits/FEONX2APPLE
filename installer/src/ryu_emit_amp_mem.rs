// SPDX-License-Identifier: MIT
//! Apply Rust's Ampere memory plans to the disposable translator. The
//! managed half keeps IR object identities, live accessor queries and the
//! resource manager. Planning is batched by function with the other emitters.

use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const SHADER: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader";
const SOURCE: &str = "672e214a151deec2118d7dd206044e0a5d3586d778f30bd4b3605d84882d182a";

const INPUT: &str = r#"        public static void AIpa(EmitterContext context)
        {
            var p = context.Plan;
            Operand at = p[2] < 0 ? null : AGpr(p[2]);
            Operand index = p[0] < 0 ? null : context.IAdd(Register(p[0], RegisterType.Uniform), Const(p[1]));
            EmitIpa(context, p[3..], index, at);
        }

        public static void ALdTram(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] < 0) throw new NotSupportedException($"LDTRAM of a[0x{p[1]:x}], not a user attribute");
            for (int i = 0; i < p[0]; i++)
            {
                Operand value = context.Load(StorageKind.Input, IoVariable.UserDefinedPerVertex, null, Const(p[2] + i), Const(p[3]));
                context.Copy(AGpr(p[1] + i), value);
            }
        }

"#;

const STAGE: &str = r#"        public static void AOut(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] != 0 || p[1] != 0) EmitOut(context, p[0] != 0, p[1] != 0);
            if (p[2] < RegisterConsts.RegisterZeroIndex) context.Copy(AGpr(p[2]), AGpr(p[3]));
        }

        public static void ALepc(EmitterContext context)
        {
            var p = context.Plan;
            for (int lane = 0; lane < p[0]; lane++)
                context.Copy(AGpr(p[1] + lane), Const(lane == 0 ? (int)context.CurrOp.Address : 0));
        }

        public static void AAl2p(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] < RegisterConsts.RegisterZeroIndex)
                context.Copy(AGpr(p[0]), context.IAdd(AGpr(p[1]), Const(p[2])));
        }

        public static void ABar(EmitterContext context)
        {
            int invalidMode = context.Plan[0];
            if (invalidMode != 0) throw AFail(context, $"BAR mode {invalidMode}");
            context.Barrier();
        }

        public static void AIsberd(EmitterContext context)
        {
            var p = context.Plan;
            var gpu = context.TranslatorContext.GpuAccessor;
            int[] stage = gpu.QueryAmpereStageMemory();
            if (stage == null)
            {
                if (p[3] < RegisterConsts.RegisterZeroIndex) context.Copy(AGpr(p[3]), AGpr(p[2]));
                return;
            }
            if (p[0] < 0) throw AFail(context, $"ISBERD mode {p[1]:x2} in a task or mesh shader");
            int words = p[0] == 1 ? gpu.QueryAmpereStageInputWords() : 0;
            int id = words > 0 ? context.ResourceManager.GetStageInputMemoryId(words) : -1;
            Operand address = p[0] == 0 ? Const(stage[0])
                : context.IAdd(AGpr(p[2]), Const((words > 0 ? 0 : stage[p[0]]) + p[4]));
            EmitLocal(context, StorageKind.SharedMemory, p[5..], address, id);
        }

        public static void AStageOut(EmitterContext context)
        {
            var p = context.Plan;
            int[] stage = context.TranslatorContext.GpuAccessor.QueryAmpereStageMemory();
            if (stage == null || p[0] < 0)
                throw AFail(context, $"stage output store mode {p[1]:x2} outside a task or mesh shader");
            if (p[0] == 4) return;
            if (p[0] == 5)
            {
                Operand raw = context.IAdd(AGpr(p[2]), Const(stage[3] + p[4]));
                Operand wordOffset = context.ShiftRightU32(raw, Const(2));
                Operand v = AGpr(p[3]);
                Operand b0 = context.BitwiseAnd(context.ShiftRightU32(v, Const(24)), Const(0xff));
                Operand b1 = context.BitwiseAnd(context.ShiftRightU32(v, Const(8)), Const(0xff00));
                Operand b2 = context.BitwiseAnd(context.ShiftLeft(v, Const(8)), Const(0xff0000));
                Operand b3 = context.ShiftLeft(v, Const(24));
                Operand swapped = context.BitwiseOr(context.BitwiseOr(b0, b1), context.BitwiseOr(b2, b3));
                context.Store(StorageKind.SharedMemory, context.ResourceManager.SharedMemoryId, wordOffset, swapped);
                return;
            }
            Operand address = context.IAdd(AGpr(p[2]), Const(stage[p[0]] + p[4]));
            EmitLocal(context, StorageKind.SharedMemory, p[5..], address);
        }

"#;

const ATTR: &str = r#"        public static void AAld(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] < 0) throw AFail(context, "ALD with an offset register and an address");
            EmitAld(context, p[1..]);
        }

        public static void AAst(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] < 0) throw AFail(context, "AST with an offset register and an address");
            if (p[0] == 0)
            {
                EmitAst(context, p[1..]);
                return;
            }
            Operand address = GetSrcReg(context, p[1]);
            for (int i = 0; i < p[0]; i++)
                AStorePatchIndexed(context, context.IAdd(address, Const(p[3] + i * 4)), GetSrcReg(context, p[2] + i));
        }

"#;

const MEMORY: &str = r#"        // Keep the 64-bit address additions in the order recognized by GlobalToStorage.
        private static (Operand, Operand) AAddress(EmitterContext c, ReadOnlySpan<int> p, int lane, Operand lo = null, Operand hi = null)
        {
            lo ??= AGpr(p[0]);
            hi ??= AGpr(p[1]);
            if (p[2] != RegisterConsts.UniformZeroIndex)
            {
                Operand ur = Register(p[2], RegisterType.Uniform);
                Operand sum = c.IAdd(ur, lo);
                Operand carry = c.ConditionalSelect(c.ICompareLessUnsigned(sum, ur), Const(1), Const(0));
                hi = c.IAdd(c.IAdd(Register(p[3], RegisterType.Uniform), hi), carry);
                lo = sum;
            }
            int offset = unchecked(p[4] + 4 * lane);
            if (offset != 0)
            {
                Operand sum = c.IAdd(lo, Const(offset));
                Operand carry = offset > 0
                    ? c.ConditionalSelect(c.ICompareLessUnsigned(sum, lo), Const(1), Const(0))
                    : c.ConditionalSelect(c.ICompareGreaterUnsigned(sum, lo), Const(-1), Const(0));
                hi = c.IAdd(hi, carry);
                lo = sum;
            }
            return (lo, hi);
        }

        private static Operand ALoadPredicate(EmitterContext c, int predicate, bool uniform)
        {
            if (predicate < 0) return null;
            Operand value = Register(predicate & 7, uniform ? RegisterType.UniformPredicate : RegisterType.Predicate);
            return (predicate & 8) == 0 ? value : c.BitwiseNot(value);
        }

        private static void AMarkGlobal(Operation op, int count, int group, int lane, bool coherent)
        {
            if (count != 0)
            {
                op.GlobalVectorCount = count;
                op.GlobalVectorGroup = group;
                op.GlobalVectorWord = lane;
            }
            op.GlobalCoherent = coherent;
        }

        [System.Runtime.CompilerServices.InlineArray(4)]
        private struct AAddressBlock { private (Operand Lo, Operand Hi) _first; }

        public static void ALdg(EmitterContext context) => AGlobalLoad(context);
        public static void AUldg(EmitterContext context) => AGlobalLoad(context);

        private static void AGlobalLoad(EmitterContext c)
        {
            var p = c.Plan;
            if (p[0] < 0) throw AFail(c, $"ULDG form {p[1]:x8}");
            bool uniform = p[12] != 0;
            var file = uniform ? RegisterType.Uniform : RegisterType.Gpr;
            Operand predicate = uniform ? null : ALoadPredicate(c, p[10], false);
            // Capture the uniform pair once. URd may alias the address registers.
            Operand baseLo = uniform ? Register(p[0], file) : null;
            Operand baseHi = uniform ? Register(p[1], file) : null;
            AAddressBlock addresses = default;
            for (int i = 0; i < p[6]; i++)
            {
                var (lo, hi) = AAddress(c, p, i, baseLo, baseHi);
                addresses[i] = (c.Copy(lo), c.Copy(hi));
            }
            if (uniform) predicate = ALoadPredicate(c, p[10], true);
            Operand skip = null;
            if (predicate != null)
            {
                for (int i = 0; i < p[7]; i++) c.Copy(Register(p[11] + i, file), Const(0));
                skip = Label();
                if (uniform) c.BranchIfTrue(skip, predicate);
                else c.BranchIfFalse(skip, predicate);
            }
            int group = p[8] == 0 ? 0 : ++c.GlobalVectorGroups;
            for (int i = 0; i < p[7]; i++)
            {
                var (lo, hi) = addresses[i];
                Operand value = c.Load((StorageKind)p[5], lo, hi);
                if (value.AsgOp is Operation op) AMarkGlobal(op, p[8], group, i, p[9] != 0);
                c.Copy(Register(p[11] + i, file), value);
            }
            if (skip != null) c.MarkLabel(skip);
        }

        public static void AStg(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] < 0) throw AFail(context, $"STG size {(LsSize)p[1]}");
            int group = p[8] == 0 ? 0 : ++context.GlobalVectorGroups;
            for (int i = 0; i < p[7]; i++)
            {
                Operand value = AGpr(p[11] + i);
                var (lo, hi) = AAddress(context, p, i);
                Operation store = new(Instruction.Store, (StorageKind)p[5], null, lo, hi, value);
                AMarkGlobal(store, p[8], group, i, p[9] != 0);
                context.Add(store);
            }
        }

        private static Operand AScaledAddress(EmitterContext c, int ra, int shift, int ur)
        {
            Operand addr = AGpr(ra);
            if (shift != 0) addr = c.ShiftLeft(addr, Const(shift));
            return ur == RegisterConsts.UniformZeroIndex ? addr : c.IAdd(addr, Register(ur, RegisterType.Uniform));
        }

        // LDSM also uses this helper, with mode bits in place of the stride.
        private static Operand ALocalAddress(EmitterContext c, AmpereOp x, int urLo, bool stride = true)
        {
            int scale = stride && x.Ra != RegisterConsts.RegisterZeroIndex ? x.Bits(78, 80) : 0;
            return AScaledAddress(c, x.Ra, scale == 0 ? 0 : scale + 1,
                x.Bit(91) ? x.Bits(urLo, urLo + 6) : RegisterConsts.UniformZeroIndex);
        }

        public static void ALdLocalShared(EmitterContext context) => ALocal(context);
        public static void AStLocalShared(EmitterContext context) => ALocal(context);

        private static void ALocal(EmitterContext c)
        {
            var p = c.Plan;
            EmitLocal(c, (StorageKind)p[3], p[4..], AScaledAddress(c, p[0], p[1], p[2]));
        }

        public static void ARed(EmitterContext context) => AAtomic(context);
        public static void AAtomg(EmitterContext context) => AAtomic(context);
        public static void AAtomgCas(EmitterContext context) => AAtomic(context);
        public static void AAtoms(EmitterContext context) => AAtomic(context);
        public static void AAtomsCas(EmitterContext context) => AAtomic(context);

        private static void AAtomic(EmitterContext c)
        {
            var p = c.Plan;
            if (p[0] == -1) throw AFail(c, $"ATOMG.CAS size {p[1]}");
            if (p[0] == -2) throw AFail(c, "ATOMS with a uniform register");
            var storage = (StorageKind)p[5];
            Operand lo, hi, result;
            if (storage == StorageKind.SharedMemory)
            {
                Operand addr = AScaledAddress(c, p[0], p[1], p[2]);
                hi = c.ShiftRightU32(c.IAdd(addr, Const(p[4])), Const(2));
                lo = Const(c.ResourceManager.SharedMemoryId);
            }
            else (lo, hi) = AAddress(c, p, 0);

            int mode = p[9];
            Operand value = mode == 5 ? Const(1) : AGpr(p[7]);
            if (mode is 1 or 2)
            {
                Operand loop = Label();
                c.MarkLabel(loop);
                result = c.Load(storage, lo, hi);
                Operand next = mode == 1
                    ? c.ConditionalSelect(c.ICompareGreaterOrEqualUnsigned(result, value), Const(0), c.IAdd(result, Const(1)))
                    : c.ConditionalSelect(c.BitwiseOr(c.ICompareEqual(result, Const(0)), c.ICompareGreaterUnsigned(result, value)), value, c.IAdd(result, Const(-1)));
                Operand prev = c.AtomicCompareAndSwap(storage, lo, hi, result, next);
                c.BranchIfFalse(loop, c.ICompareEqual(prev, result));
            }
            else if (mode is 3 or 4)
            {
                Operand expected = c.Copy(value);
                Operand old = c.AtomicCompareAndSwap(storage, lo, hi, expected, AGpr(p[8]));
                result = mode == 3 ? old : c.ConditionalSelect(c.ICompareEqual(old, expected), Const(1), Const(0));
            }
            else result = EmitAtomicOp(c, storage, p[10..], lo, hi, value);
            if (p[6] >= 0) c.Copy(AGpr(p[6]), result);
        }

"#;

const TEXTURE: &str = r#"        private static (int Handle, int Slot) ATextureHandle(EmitterContext context, int bank, int offset)
        {
            if (bank < 0) return (0, TextureOperation.DefaultCbufSlot);
            (bank, offset) = AMapC0(context, bank, offset);
            return (offset >> 2, bank == 2 ? TextureOperation.DefaultCbufSlot : bank);
        }

        public static void ASurface(EmitterContext context) => AApplySurface(context);
        public static void ASured(EmitterContext context) => AApplySurface(context);
        public static void ASuatom(EmitterContext context) => AApplySurface(context);
        public static void ASuatomCas(EmitterContext context) => AApplySurface(context);

        private static void AApplySurface(EmitterContext context)
        {
            var p = context.Plan;
            if (p[2] == 1) throw AFail(context, $"SURED form {p[3]:x8}");
            var (handle, slot) = ATextureHandle(context, p[0], p[1]);
            if (p[2] == 2) throw AFail(context, "SUATOM with a predicate result");
            if (p[2] == 3) throw AFail(context, "SUATOM.CAS with a predicate result");
            ApplySurface(context, p[4..], handle, slot);
        }

        [System.Runtime.CompilerServices.InlineArray(11)]
        private struct ATextureInputs { private Operand _first; }

        public static void ATex(EmitterContext context) => AApplyTexture(context);
        public static void ATxq(EmitterContext context) => AApplyTexture(context);

        private static void AApplyTexture(EmitterContext c)
        {
            var p = c.Plan;
            int op = p[0];
            Operand uniform = p[1] < 0 ? null : p[1] == RegisterConsts.UniformZeroIndex
                ? Const(0) : c.Copy(Register(p[1], RegisterType.Uniform));
            if (op < 0 && op != -6)
                throw AFail(c, op switch
                {
                    -1 => "texture dimension 6",
                    -2 => "texture residency predicate",
                    -3 => $"TEX lod mode {p[2]}",
                    -4 => $"TLD lod mode {p[2]}",
                    _ => "TLD4 offset mode 3",
                });

            var (handle, slot) = ATextureHandle(c, p[2], p[3]);
            if (op == -6) throw AFail(c, "texture .SCR with more than four sources");
            var type = (SamplerType)p[4];
            var flags = (TextureFlags)p[5];
            bool bindless = p[2] < 0;
            int meta = -1;
            var gpu = c.TranslatorContext.GpuAccessor;
            if (op >= 2)
            {
                if (!bindless) meta = gpu.QueryTextureMetadataSlot(handle, slot);
                type = bindless || meta >= 0 ? SamplerType.Texture2D : gpu.QuerySamplerType(handle, slot);
            }

            int cursor = 11;
            ATextureInputs reads = default;
            for (int i = 0; i < p[7]; i++)
            {
                int reg = p[cursor++];
                reads[i] = reg == RegisterConsts.RegisterZeroIndex ? Const(0) : c.Copy(AGpr(reg));
            }
            if (op > 3) throw AFail(c, $"TXQ query {op - 2}");

            // Only a plain 1D fetch can name a buffer. Its two trailing
            // zeros represent the extra coordinate and the explicit LOD.
            int length = p[8];
            if ((flags & TextureFlags.RowWrap) != 0)
            {
                if (gpu.QuerySamplerType(handle) == SamplerType.TextureBuffer)
                {
                    length--;
                    type = SamplerType.Texture1D;
                    flags &= ~TextureFlags.RowWrap;
                    if (gpu.QuerySamplerType(handle) == SamplerType.TextureBuffer)
                    {
                        length--;
                        type = SamplerType.TextureBuffer;
                        flags &= ~TextureFlags.LodLevel;
                    }
                }
                else gpu.RecordTexelFetch1D(handle);
            }
            Operand[] sources = new Operand[length];
            for (int i = 0; i < sources.Length; i++)
            {
                int selector = p[cursor + i];
                if (selector < 0) sources[i] = selector == -5 ? uniform : Const(~selector);
                else
                {
                    Operand value = reads[selector & 255];
                    int width = selector >> 16;
                    sources[i] = width switch
                    {
                        0 => value,
                        1 => c.BitwiseAnd(value, Const(0xffff)),
                        _ => c.BitfieldExtractS32(value, Const((selector >> 8) & 255), Const(width)),
                    };
                }
            }
            cursor += p[8];
            Operand[] results = new Operand[p[9]];
            for (int i = 0; i < results.Length; i++) results[i] = Local();

            Instruction inst = op switch
            {
                0 => Instruction.TextureSample,
                1 => Instruction.Lod,
                2 => Instruction.TextureQuerySize,
                _ => Instruction.TextureQuerySamples,
            };
            SetBindingPair binding = bindless ? default :
                meta >= 0 ? new SetBindingPair(TextureOperation.SlotQuerySet, meta) :
                c.ResourceManager.GetTextureOrImageBinding(inst, type, TextureFormat.Unknown, flags, slot, handle);
            if (op == 0)
                c.TextureSample(type, flags, binding, p[6], results, sources);
            else
            {
                for (int i = 0; i < results.Length; i++)
                {
                    int component = p[cursor++];
                    Operand value = component < 0 ? Const(0) : op switch
                    {
                        1 => c.FP32ConvertToS32(c.FPMultiply(c.Lod(type, flags, binding, component, sources), ConstF(256f))),
                        2 => c.TextureQuerySize(type, flags, binding, component, sources),
                        _ => c.TextureQuerySamples(type, flags, binding, sources),
                    };
                    c.Copy(results[i], value);
                }
            }
            for (int i = 0; i < p[10]; i++)
            {
                int reg = p[cursor++];
                Operand value = results[i];
                if (reg < 0)
                {
                    reg = ~reg;
                    int high = i * 2 + 1;
                    value = c.PackHalf2x16(results[high - 1], high < results.Length ? results[high] : ConstF(0));
                }
                if (reg < RegisterConsts.RegisterZeroIndex) c.Copy(AGpr(reg), value);
            }
        }
    }
}
"#;

fn lower(source: &str) -> Result<String> {
    let section = |start: &str, end: &str| -> Result<&str> {
        let a = source
            .find(start)
            .with_context(|| format!("Missing Ampere emitter {start}"))?;
        let b = source
            .find(end)
            .with_context(|| format!("Missing Ampere emitter {end}"))?;
        source.get(a..b).context("Unexpected Ampere emitter order")
    };
    // ryu_ampere::apply consumes both registration methods before this
    // pass and emits their Rust-built row table in InstEmitAmpere.cs.
    let header = source
        .split_once("        public static void RegisterAmpereMemory(")
        .context("Missing Ampere memory registration")?
        .0
        .replace(
            "using System.Collections.Generic;\nusing System.Numerics;\n",
            "",
        );
    let patch = section(
        "        private static void AStorePatchIndexed(",
        "        // ---- global memory ----",
    )?;
    let barrier = section("        // MEMBAR:", "        // ATOMS.CAS Rd,")?;
    let output = format!("{header}{INPUT}{STAGE}{ATTR}{patch}{MEMORY}{barrier}{TEXTURE}");
    for method in source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("public static void "))
        .filter_map(|s| s.split_once('(').map(|v| v.0))
        .filter(|name| !matches!(*name, "RegisterAmpereMemory" | "RegisterAmpereGeometry"))
    {
        ensure!(
            output
                .matches(&format!("public static void {method}("))
                .count()
                == 1,
            "Missing Ampere emitter {method}"
        );
    }
    Ok(output)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join(SHADER);
    for (name, digest) in [
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "IntermediateRepresentation/TextureFlags.cs",
            "aa22b565cb2057812569c102ece2fcf9658c8f936ae6beb4d46d0feb4f3a5427",
        ),
        (
            "Decoders/AmpereOp.cs",
            "7c18fec6e7a7b5327a2a17ab131f66ee793327d448369b8242afe22eb5197975",
        ),
        (
            "Decoders/RegisterConsts.cs",
            "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
        ),
        (
            "Translation/AttributeConsts.cs",
            "b791b5a5145f2868b7207b458d8680981f1ee50cf6bbd024aaa4a3e60d65c3a9",
        ),
        (
            "SamplerType.cs",
            "37ea0446fac9f1d8bc500f7e06e2b71bbd643969535330e0fb98104d179f962b",
        ),
    ] {
        pinned(&shader.join(name), digest)?;
    }
    let path = shader.join("Instructions/InstEmitAmpereMem.cs");
    fs::write(&path, lower(&pinned(&path, SOURCE)?)?)?;
    Ok(())
}
