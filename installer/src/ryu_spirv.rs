//! Adapt only the verified, disposable Spv.Generator sources. The managed
//! side flattens the object graph once without per-instruction native calls.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_spirv_generate")]
        private static extern int GenerateSpirv(ref uint input, uint words, ref byte output, uint capacity);

        // One array per batch, borrowed until the synchronous Rust call returns.
        // Keep the wire layout in sync with translator/src/spirv.rs.
        private sealed class Batch : IDisposable
        {
            private uint[] _words;
            private int _used = 16; // version, bound, addressing, memory, twelve section ends
            private int _length = 8; // emitted header and OpMemoryModel, in words

            internal Batch(Module module)
            {
                _words = System.Buffers.ArrayPool<uint>.Shared.Rent(checked(256 + module._functionsDefinitions.Count * 8));
                _words[0] = module._version;
                _words[1] = module._bound;
                _words[2] = (uint)module._addressingModel;
                _words[3] = (uint)module._memoryModel;
            }

            public void Dispose() => System.Buffers.ArrayPool<uint>.Shared.Return(_words);

            private void Grow(int count)
            {
                uint[] data = System.Buffers.ArrayPool<uint>.Shared.Rent(checked(_used + count));
                _words.AsSpan(0, _used).CopyTo(data);
                System.Buffers.ArrayPool<uint>.Shared.Return(_words);
                _words = data;
            }

            private void Add(uint word)
            {
                if (_used == _words.Length) Grow(1);
                _words[_used++] = word;
            }

            private void Text(string text)
            {
                int size = text.Length / 4 + 1;
                if (size > _words.Length - _used) Grow(size);
                Span<uint> dst = _words.AsSpan(_used, size);
                dst[^1] = 0;
                System.Text.Encoding.ASCII.GetBytes(text.AsSpan(), System.Runtime.InteropServices.MemoryMarshal.AsBytes(dst));
                _used += size;
            }

            internal void Capabilities(List<Capability> caps)
            {
                foreach (Capability cap in caps) Add((uint)cap);
                _length = checked(_length + 2 * caps.Count);
                _words[4] = (uint)_used;
            }

            internal void Extensions(List<string> extensions)
            {
                int start = _used;
                foreach (string ext in extensions)
                {
                    Add((uint)(ext.Length / 4 + 1));
                    Text(ext);
                }
                _length = checked(_length + (_used - start));
                _words[5] = (uint)_used;
            }

            internal void Records(int section, IEnumerable<Instruction> list)
            {
                foreach (Instruction inst in list)
                {
                    Add((uint)inst.Opcode);
                    uint type = inst.ResultTypeId;
                    Add(type);
                    Add(inst.Id);
                    int count = _used;
                    Add(0);
                    foreach (IOperand op in inst.Arguments)
                    {
                        switch (op)
                        {
                            case Instruction instruction:
                                Add(instruction.BoundId());
                                break;
                            case LiteralInteger number:
                                Add((uint)number.Bits);
                                if (number.WordCount == 2) Add((uint)(number.Bits >> 32));
                                break;
                            case LiteralString text:
                                Text(text.ToString());
                                break;
                            default:
                                throw new InvalidOperationException("Unsupported SPIR-V operand");
                        }
                    }
                    _words[count] = (uint)(_used - count - 1);
                    _length = checked(_length + (_used - count) +
                        (inst.Id != Instruction.InvalidId ? 1 : 0) + (type != Instruction.InvalidId ? 1 : 0));
                }
                _words[4 + section] = (uint)_used;
            }

            internal byte[] Finish()
            {
                byte[] result = new byte[checked(_length * 4)];
                int error = GenerateSpirv(ref _words[0], (uint)_used, ref result[0], (uint)_length);
                if (error != 0) throw new InvalidOperationException($"SPIR-V generation failed ({error})");
                return result;
            }
        }

        public byte[] Generate()
        {
            try
            {
                using Batch batch = new(this);
                batch.Capabilities(_capabilities);
                batch.Extensions(_extensions);
                batch.Records(2, _extInstImports.Values);
                batch.Records(3, _entrypoints);
                batch.Records(4, _executionModes);
                batch.Records(5, _debug);
                batch.Records(6, _annotations);
                batch.Records(7, _typeDeclarationsList);
                batch.Records(8, _globals);
                batch.Records(9, _constants.Values);
                batch.Records(10, _functionsDeclarations);
                batch.Records(11, _functionsDefinitions);
                return batch.Finish();
            }
            finally
            {
                _instPool.Clear();
                _integerPool.Clear();
                LiteralInteger.UnregisterPool();
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Spv.Generator");
    let path = dir.join("Module.cs");
    let mut module = crate::pinned(
        &path,
        "bcd13e6e535ba1e81c136c96a779d7f7b0d0728f4cc4939d56e86bcee16450e1",
    )?;
    let start = module
        .find("        public byte[] Generate()")
        .context("Missing SPIR-V generator")?;
    module.truncate(start);
    module.push_str(BRIDGE);

    let op = dir.join("Instruction.cs");
    let mut instruction = crate::pinned(
        &op,
        "d7e3f93669ebc1f14168744fd4e7416dccefd828fc90463a94bf1d475f9f23bc",
    )?;
    let start = instruction
        .find("        public void Write(BinaryWriter writer)")
        .context("Missing SPIR-V instruction writer")?;
    let check = instruction
        .find("            Debug.Assert(Id != InvalidId);")
        .context("Missing operand validation")?;
    ensure!(check > start, "Unexpected SPIR-V operand hooks");
    instruction.replace_range(
        start..check,
        r#"        internal Span<IOperand> Arguments => _operands.AsSpan();
        internal uint ResultTypeId => _resultType?.BoundId() ?? InvalidId;
        public void WriteOperand(BinaryWriter writer) => writer.Write(BoundId());

        internal uint BoundId()
        {
"#,
    );
    ensure!(
        instruction.matches("writer.Write(Id);").count() == 1,
        "Missing SPIR-V ID write"
    );
    let num = dir.join("LiteralInteger.cs");
    let integer = crate::pinned(
        &num,
        "cd6e87def5fbb4417f1a4680fdcd7656174b11668c6b0a64e7570a382b641ecd",
    )?;
    let field = "private ulong _data;";
    ensure!(
        integer.matches(field).count() == 1,
        "Missing SPIR-V literal value"
    );
    fs::write(
        num,
        integer.replace(
            field,
            "private ulong _data;\n        internal ulong Bits => _data;",
        ),
    )?;
    fs::write(op, instruction.replace("writer.Write(Id);", "return Id;"))?;
    fs::write(path, module)?;
    Ok(())
}
