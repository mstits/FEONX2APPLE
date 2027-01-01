// SPDX-License-Identifier: MIT
//! TensorPass.Prepare from Ryujinx.Graphics.Shader/Translation/Transforms.
//! Copyright (c) Ryujinx Team and Contributors, 2026 nxnative contributors.
//!
//! A direct load, reused accumulator or kept fragment is a promise the
//! Metal helper can rely on. Attach these arguments while the operations
//! are still SSA, before expanding matrix reads and permutes into shuffles.

use crate::ir::{Inst, V, op};
use crate::opt;
use crate::tensor_lower::{Block, Edit, Graph, Op, Value};
use anyhow::{Result, anyhow, ensure};
use std::collections::HashMap;

const A_REUSE: i32 = 1;
const A_DIRECT: i32 = 16;
const A_GATHER: i32 = 64;

struct Operands {
    ids: HashMap<V, i32>,
    source: Vec<V>,
    values: Vec<Value>,
}

impl Operands {
    fn new() -> Self {
        // Slot zero is the planner's absent value (e.g. missing MOVM).
        Self {
            ids: HashMap::new(),
            source: vec![V::Const(0)],
            values: vec![Value {
                def: -1,
                ..Value::default()
            }],
        }
    }

    fn id(&mut self, value: V) -> i32 {
        *self.ids.entry(value).or_insert_with(|| {
            let index = self.source.len() as i32;
            self.source.push(value);
            let (kind, bits) = match value {
                V::Arg(i) => (0, i),
                V::Const(bits) => (1, bits),
                V::Cbuf(slot, word) => (2, slot << 27 | word),
                V::Label(_) => (3, 0),
                V::Local(_) => (4, 0),
                V::Reg(i, bank) => (5, bank << 24 | i),
                V::Undef => (6, 0),
            };
            self.values.push(Value {
                kind,
                bits,
                def: -1,
                header: -1,
                ..Value::default()
            });
            index
        })
    }
}

// Only the uses of HMMA results are needed. A single consumer reading
// the same value twice counts once, as in the original use set.
fn uses(code: &[Inst], calls: &[usize]) -> Result<Vec<[Vec<i32>; 2]>> {
    let mut producers = HashMap::with_capacity(2 * calls.len());
    for (index, &i) in calls.iter().enumerate() {
        let inst = &code[i];
        ensure!(
            inst.src.len() == 11 && inst.dst.len() == 2,
            "Invalid HMMA input shape"
        );
        for (k, &dest) in inst.dst.iter().enumerate() {
            ensure!(
                matches!(dest, V::Local(_)) && producers.insert(dest, (index, k)).is_none(),
                "Expected distinct SSA destinations for HMMA"
            );
        }
    }
    let mut users = vec![[Vec::new(), Vec::new()]; calls.len()];
    for (i, inst) in code.iter().enumerate() {
        for v in &inst.src {
            if let Some(&(index, k)) = producers.get(v) {
                let list = &mut users[index][k];
                if list.last() != Some(&(i as i32)) {
                    list.push(i as i32);
                }
            }
        }
    }
    Ok(users)
}

fn analyze(
    code: &[Inst],
    calls: &[usize],
    local: [i32; 3],
    operands: &mut Operands,
) -> Result<Vec<Edit>> {
    let cfg = opt::Graph::new(code)?;
    let uses = uses(code, calls)?;
    let mut ids = Vec::with_capacity(3 * code.len());
    for (i, inst) in code.iter().enumerate() {
        ids.extend(inst.src.iter().map(|&v| operands.id(v)));
        for &dest in &inst.dst {
            let id = operands.id(dest);
            if let V::Local(_) = dest {
                let value = &mut operands.values[id as usize];
                if value.def == -1 {
                    value.def = i as i32;
                } else {
                    // The optimizer can leave a mutable temporary. It cannot
                    // justify a direct LDSM load or accumulator reuse.
                    value.def = -2;
                    value.split = 1;
                }
            }
            ids.push(id);
        }
    }

    // Index existing slices instead of serializing and reparsing the old
    // native bridge graph. Keep edge identity and predecessor order.
    let predecessors: Vec<_> = cfg
        .blocks
        .iter()
        .flat_map(|b| b.pred.iter().map(|&i| i as i32))
        .collect();
    let mut blocks = Vec::with_capacity(cfg.blocks.len());
    let mut ops = Vec::with_capacity(code.len());
    let mut rest = ids.as_slice();
    let mut preds = predecessors.as_slice();
    for (index, block) in cfg.blocks.iter().enumerate() {
        let (incoming, remaining) = preds.split_at(block.pred.len());
        preds = remaining;
        blocks.push(Block {
            next: block.next.map_or(-1, |i| i as i32),
            branch: block.branch.map_or(-1, |i| i as i32),
            dom: block.dom as i32,
            preds: incoming,
            nodes: block.start..block.end,
        });
        let (mut epoch, mut ordinal) = (0, 0);
        for inst in &code[block.start..block.end] {
            let (src, tail) = rest.split_at(inst.src.len());
            let (dst, tail) = tail.split_at(inst.dst.len());
            rest = tail;
            let mut item = Op {
                inst: inst.op,
                storage: inst.storage,
                src,
                dst,
                block: index,
                epoch,
                ordinal: -1,
            };
            if inst.op == op::MATRIX_MULTIPLY_ADD {
                item.ordinal = ordinal;
                ordinal += 1;
            } else if item.writes_shared() {
                epoch += 1;
            }
            ops.push(item);
        }
    }
    let graph = Graph {
        x: local[0],
        y: local[1],
        active: blocks.len(),
        blocks,
        ops,
        users: uses
            .iter()
            .map(|[a, b]| [a.as_slice(), b.as_slice()])
            .collect(),
    };
    let mut edits = vec![Edit::default(); calls.len()];
    graph
        .plan(&mut operands.values, &mut edits)
        .ok_or_else(|| anyhow!("Invalid tensor function graph"))?;
    if std::env::var_os("DMSH_TENSOR_TRACE").as_deref() == Some(std::ffi::OsStr::new("1")) {
        for (&index, edit) in calls.iter().zip(&edits) {
            trace(&graph, &operands.values, index, edit);
        }
    }
    Ok(edits)
}

pub(super) fn prepare(code: &mut [Inst], local: [i32; 3]) -> Result<()> {
    let calls: Vec<_> = code
        .iter()
        .enumerate()
        .filter_map(|(i, inst)| (inst.op == op::MATRIX_MULTIPLY_ADD).then_some(i))
        .collect();
    if calls.is_empty() {
        return Ok(());
    }
    let mut operands = Operands::new();
    let edits = analyze(code, &calls, local, &mut operands)?;
    for (index, edit) in calls.into_iter().zip(edits) {
        let addr = if edit.flags & (A_DIRECT | A_GATHER) == 0 {
            V::Const(0)
        } else {
            operands.source[edit.address as usize]
        };
        let args = &mut code[index].src;
        args.reserve(9);
        args.extend([V::Const(edit.flags), addr]);
        args.extend(edit.offsets.map(V::Const));
        args.push(V::Const(edit.stride));
        args.extend(edit.moved.map(|id| operands.source[id as usize]));
        debug_assert_eq!(args.len(), super::helper::MMA_INPUTS + 1);
    }
    Ok(())
}

// Diagnostics use the same pinned names as the shader log, including the
// modifier suffix on floating-point operations.
pub(crate) fn instruction_name(inst: i32) -> String {
    let name = OP_NAMES
        .get((inst & op::MASK) as usize)
        .copied()
        .unwrap_or("?");
    match inst & !op::MASK {
        op::FP32 => format!("{name}, FP32"),
        op::FP64 => format!("{name}, FP64"),
        _ => name.to_owned(),
    }
}

fn kind_name(value: Value) -> &'static str {
    match value.kind {
        0 => "Argument",
        1 => "Constant",
        2 => "ConstantBuffer",
        3 => "Label",
        4 => "LocalVariable",
        5 => "Register",
        _ => "Undefined",
    }
}

fn storage_name(op: &Op<'_>) -> &'static str {
    STORAGE_NAMES
        .get(op.storage as usize)
        .copied()
        .unwrap_or("?")
}

fn describe(graph: &Graph<'_>, values: &[Value], index: i32, depth: u8, before: i32) -> String {
    let v = values[index as usize];
    if v.kind == 1 {
        return v.bits.to_string();
    }
    if v.kind != 4 {
        return kind_name(v).into();
    }
    if v.split == 0 || v.split >= before {
        return "U".into();
    }
    if depth > 8 {
        return "…".into();
    }
    let Some(inst) = graph.ops.get(v.def as usize) else {
        return "?".into();
    };
    let name = match inst.inst {
        -1 => {
            let header = v.header;
            let why = match v.why {
                0 => format!("paths meet in block {header}"),
                1 => format!("a divergent source in loop {header}"),
                code => {
                    let branch = code.unsigned_abs() as usize - 2;
                    let action = if code > 0 {
                        "leaves"
                    } else {
                        "has several back edges and branches"
                    };
                    let end = graph.blocks[branch].nodes.end;
                    let cond = graph.ops[end - 1].src[0];
                    // A phi explanation is fixed at the first visit. Its
                    // branch sees only divergences known at that point.
                    let reason = describe(graph, values, cond, depth + 1, v.def + 1);
                    format!("loop {header} {action} in block {branch} on {reason}")
                }
            };
            format!("phi[{why}]")
        }
        op::LOAD => format!("Load/{}", storage_name(inst)),
        _ => instruction_name(inst.inst),
    };
    let args: Vec<_> = inst
        .src
        .iter()
        .map(|&id| describe(graph, values, id, depth + 1, before))
        .collect();
    format!("{name}({})", args.join(", "))
}

fn trace(graph: &Graph<'_>, values: &[Value], index: usize, edit: &Edit) {
    if edit.flags & A_DIRECT != 0 || (edit.address < 0 && edit.flags & A_REUSE != 0) {
        return;
    }
    let op = &graph.ops[index];
    let reason = match edit.address {
        -1 => {
            let mut text = String::from("A not the matrices of one LDSM: ");
            for &id in &op.src[3..7] {
                let v = values[id as usize];
                if v.kind == 4
                    && let Some(d) = graph.ops.get(v.def as usize)
                    && d.inst >= 0
                {
                    text.push_str(&instruction_name(d.inst));
                    text.push('/');
                    text.push_str(storage_name(d));
                } else {
                    text.push_str(kind_name(v));
                }
                text.push(' ');
            }
            text
        }
        -2 => "A read by an LDSM in another block".into(),
        -3 => "A read before a shared memory write".into(),
        id => {
            let description = describe(graph, values, id, 0, i32::MAX);
            if edit.flags & A_GATHER != 0 {
                format!(
                    "A gathered, its LDSM rows are not U + f(lane) with f strided: {description}"
                )
            } else {
                format!(
                    "A's LDSM rows are not U + f(lane) with f strided, and A is not its four matrices: {description}"
                )
            }
        }
    };
    eprintln!("[tensor] block {} HMMA {}: {reason}", op.block, op.ordinal);
}

const OP_NAMES: [&str; 142] = [
    "0",
    "Absolute",
    "Add",
    "AtomicAdd",
    "AtomicAnd",
    "AtomicCompareAndSwap",
    "AtomicMinS32",
    "AtomicMinU32",
    "AtomicMaxS32",
    "AtomicMaxU32",
    "AtomicOr",
    "AtomicSwap",
    "AtomicXor",
    "Ballot",
    "Barrier",
    "BitCount",
    "BitfieldExtractS32",
    "BitfieldExtractU32",
    "BitfieldInsert",
    "BitfieldReverse",
    "BitwiseAnd",
    "BitwiseExclusiveOr",
    "BitwiseNot",
    "BitwiseOr",
    "Branch",
    "BranchIfFalse",
    "BranchIfTrue",
    "Call",
    "Ceiling",
    "Clamp",
    "ClampU32",
    "Comment",
    "CompareEqual",
    "CompareGreater",
    "CompareGreaterOrEqual",
    "CompareGreaterOrEqualU32",
    "CompareGreaterU32",
    "CompareLess",
    "CompareLessOrEqual",
    "CompareLessOrEqualU32",
    "CompareLessU32",
    "CompareNotEqual",
    "ConditionalSelect",
    "ConvertFP32ToFP64",
    "ConvertFP64ToFP32",
    "ConvertFP32ToS32",
    "ConvertFP32ToU32",
    "ConvertFP64ToS32",
    "ConvertFP64ToU32",
    "ConvertS32ToFP32",
    "ConvertS32ToFP64",
    "ConvertU32ToFP32",
    "ConvertU32ToFP64",
    "Copy",
    "Cosine",
    "Ddx",
    "Ddy",
    "Discard",
    "Divide",
    "EmitVertex",
    "EndPrimitive",
    "ExponentB2",
    "FSIBegin",
    "FSIEnd",
    "FindLSB",
    "FindMSBS32",
    "FindMSBU32",
    "Floor",
    "FusedMultiplyAdd",
    "HalfFusedMultiplyAdd",
    "Half2Add",
    "Half2Mul",
    "Half2Fma",
    "Half2MinMax",
    "GroupMemoryBarrier",
    "ImageLoad",
    "ImageStore",
    "ImageAtomic",
    "IsNan",
    "Load",
    "Lod",
    "LogarithmB2",
    "LogicalAnd",
    "LogicalExclusiveOr",
    "LogicalNot",
    "LogicalOr",
    "LoopBreak",
    "LoopContinue",
    "MarkLabel",
    "Maximum",
    "MaximumU32",
    "MemoryBarrier",
    "Minimum",
    "MinimumU32",
    "Modulo",
    "Multiply",
    "MultiplyHighS32",
    "MultiplyHighU32",
    "Negate",
    "PackDouble2x32",
    "PackHalf2x16",
    "ReciprocalSquareRoot",
    "Return",
    "Round",
    "ShiftLeft",
    "ShiftRightS32",
    "ShiftRightU32",
    "Shuffle",
    "ShuffleDown",
    "ShuffleUp",
    "ShuffleXor",
    "Sine",
    "SquareRoot",
    "Store",
    "Subtract",
    "SwizzleAdd",
    "TextureSample",
    "TextureQuerySamples",
    "TextureQuerySize",
    "Truncate",
    "UnpackDouble2x32",
    "UnpackHalf2x16",
    "VectorExtract",
    "VoteAll",
    "VoteAllEqual",
    "VoteAny",
    "MatrixMultiplyAdd",
    "SubgroupBarrier",
    "MatrixLoad",
    "MatrixMove",
    "RayQueryTrace",
    "Sam",
    "Ram",
    "HyperbolicTangent",
    "QuadBroadcast",
    "QuadSwap",
    "TtuStep",
    "RayQueryInit",
    "RayQueryProceed",
    "RayQueryReadHit",
    "RayQueryConfirm",
    "RayQueryTerminate",
];

pub(crate) const STORAGE_NAMES: [&str; 17] = [
    "None",
    "Input",
    "InputPerPatch",
    "Output",
    "OutputPerPatch",
    "ConstantBuffer",
    "StorageBuffer",
    "LocalMemory",
    "SharedMemory",
    "SharedMemory8",
    "SharedMemory16",
    "GlobalMemory",
    "GlobalMemoryS8",
    "GlobalMemoryS16",
    "GlobalMemoryU8",
    "GlobalMemoryU16",
    "GlobalMemoryVector",
];
