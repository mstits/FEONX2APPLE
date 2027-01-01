// SPDX-License-Identifier: MIT
//! Translation IR adapted from Ryujinx.Graphics.Shader/IntermediateRepresentation.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.
//!
//! Operands carry their full register bank and bit-level value. IDs are local
//! to one translation, including all retry passes and generated functions.

// Pinned Instruction ordinals used in the planner tables.
#[allow(dead_code)]
pub(crate) mod op {
    pub(crate) const ABSOLUTE: i32 = 1;
    pub(crate) const ADD: i32 = 2;
    pub(crate) const ATOMIC_ADD: i32 = 3;
    pub(crate) const ATOMIC_AND: i32 = 4;
    pub(crate) const ATOMIC_COMPARE_AND_SWAP: i32 = 5;
    pub(crate) const ATOMIC_MIN_S32: i32 = 6;
    pub(crate) const ATOMIC_MIN_U32: i32 = 7;
    pub(crate) const ATOMIC_MAX_S32: i32 = 8;
    pub(crate) const ATOMIC_MAX_U32: i32 = 9;
    pub(crate) const ATOMIC_OR: i32 = 10;
    pub(crate) const ATOMIC_SWAP: i32 = 11;
    pub(crate) const ATOMIC_XOR: i32 = 12;
    pub(crate) const BALLOT: i32 = 13;
    pub(crate) const BARRIER: i32 = 14;
    pub(crate) const BIT_COUNT: i32 = 15;
    pub(crate) const BITFIELD_EXTRACT_S32: i32 = 16;
    pub(crate) const BITFIELD_EXTRACT_U32: i32 = 17;
    pub(crate) const BITFIELD_INSERT: i32 = 18;
    pub(crate) const BITFIELD_REVERSE: i32 = 19;
    pub(crate) const BITWISE_AND: i32 = 20;
    pub(crate) const BITWISE_EXCLUSIVE_OR: i32 = 21;
    pub(crate) const BITWISE_NOT: i32 = 22;
    pub(crate) const BITWISE_OR: i32 = 23;
    pub(crate) const BRANCH: i32 = 24;
    pub(crate) const BRANCH_IF_FALSE: i32 = 25;
    pub(crate) const BRANCH_IF_TRUE: i32 = 26;
    pub(crate) const CALL: i32 = 27;
    pub(crate) const CEILING: i32 = 28;
    pub(crate) const CLAMP: i32 = 29;
    pub(crate) const CLAMP_U32: i32 = 30;
    pub(crate) const COMMENT: i32 = 31;
    pub(crate) const COMPARE_EQUAL: i32 = 32;
    pub(crate) const COMPARE_GREATER: i32 = 33;
    pub(crate) const COMPARE_GREATER_OR_EQUAL: i32 = 34;
    pub(crate) const COMPARE_GREATER_OR_EQUAL_U32: i32 = 35;
    pub(crate) const COMPARE_GREATER_U32: i32 = 36;
    pub(crate) const COMPARE_LESS: i32 = 37;
    pub(crate) const COMPARE_LESS_OR_EQUAL: i32 = 38;
    pub(crate) const COMPARE_LESS_OR_EQUAL_U32: i32 = 39;
    pub(crate) const COMPARE_LESS_U32: i32 = 40;
    pub(crate) const COMPARE_NOT_EQUAL: i32 = 41;
    pub(crate) const CONDITIONAL_SELECT: i32 = 42;
    pub(crate) const CONVERT_FP32_TO_FP64: i32 = 43;
    pub(crate) const CONVERT_FP64_TO_FP32: i32 = 44;
    pub(crate) const CONVERT_FP32_TO_S32: i32 = 45;
    pub(crate) const CONVERT_FP32_TO_U32: i32 = 46;
    pub(crate) const CONVERT_FP64_TO_S32: i32 = 47;
    pub(crate) const CONVERT_FP64_TO_U32: i32 = 48;
    pub(crate) const CONVERT_S32_TO_FP32: i32 = 49;
    pub(crate) const CONVERT_S32_TO_FP64: i32 = 50;
    pub(crate) const CONVERT_U32_TO_FP32: i32 = 51;
    pub(crate) const CONVERT_U32_TO_FP64: i32 = 52;
    pub(crate) const COPY: i32 = 53;
    pub(crate) const COSINE: i32 = 54;
    pub(crate) const DDX: i32 = 55;
    pub(crate) const DDY: i32 = 56;
    pub(crate) const DISCARD: i32 = 57;
    pub(crate) const DIVIDE: i32 = 58;
    pub(crate) const EMIT_VERTEX: i32 = 59;
    pub(crate) const END_PRIMITIVE: i32 = 60;
    pub(crate) const EXPONENT_B2: i32 = 61;
    pub(crate) const FSI_BEGIN: i32 = 62;
    pub(crate) const FSI_END: i32 = 63;
    pub(crate) const FIND_LSB: i32 = 64;
    pub(crate) const FIND_MSB_S32: i32 = 65;
    pub(crate) const FIND_MSB_U32: i32 = 66;
    pub(crate) const FLOOR: i32 = 67;
    pub(crate) const FUSED_MULTIPLY_ADD: i32 = 68;
    pub(crate) const HALF_FUSED_MULTIPLY_ADD: i32 = 69;
    pub(crate) const HALF2_ADD: i32 = 70;
    pub(crate) const HALF2_MUL: i32 = 71;
    pub(crate) const HALF2_FMA: i32 = 72;
    pub(crate) const HALF2_MIN_MAX: i32 = 73;
    pub(crate) const GROUP_MEMORY_BARRIER: i32 = 74;
    pub(crate) const IMAGE_LOAD: i32 = 75;
    pub(crate) const IMAGE_STORE: i32 = 76;
    pub(crate) const IMAGE_ATOMIC: i32 = 77;
    pub(crate) const IS_NAN: i32 = 78;
    pub(crate) const LOAD: i32 = 79;
    pub(crate) const LOD: i32 = 80;
    pub(crate) const LOGARITHM_B2: i32 = 81;
    pub(crate) const LOGICAL_AND: i32 = 82;
    pub(crate) const LOGICAL_EXCLUSIVE_OR: i32 = 83;
    pub(crate) const LOGICAL_NOT: i32 = 84;
    pub(crate) const LOGICAL_OR: i32 = 85;
    pub(crate) const LOOP_BREAK: i32 = 86;
    pub(crate) const LOOP_CONTINUE: i32 = 87;
    pub(crate) const MARK_LABEL: i32 = 88;
    pub(crate) const MAXIMUM: i32 = 89;
    pub(crate) const MAXIMUM_U32: i32 = 90;
    pub(crate) const MEMORY_BARRIER: i32 = 91;
    pub(crate) const MINIMUM: i32 = 92;
    pub(crate) const MINIMUM_U32: i32 = 93;
    pub(crate) const MODULO: i32 = 94;
    pub(crate) const MULTIPLY: i32 = 95;
    pub(crate) const MULTIPLY_HIGH_S32: i32 = 96;
    pub(crate) const MULTIPLY_HIGH_U32: i32 = 97;
    pub(crate) const NEGATE: i32 = 98;
    pub(crate) const PACK_DOUBLE2X32: i32 = 99;
    pub(crate) const PACK_HALF2X16: i32 = 100;
    pub(crate) const RECIPROCAL_SQUARE_ROOT: i32 = 101;
    pub(crate) const RETURN: i32 = 102;
    pub(crate) const ROUND: i32 = 103;
    pub(crate) const SHIFT_LEFT: i32 = 104;
    pub(crate) const SHIFT_RIGHT_S32: i32 = 105;
    pub(crate) const SHIFT_RIGHT_U32: i32 = 106;
    pub(crate) const SHUFFLE: i32 = 107;
    pub(crate) const SHUFFLE_DOWN: i32 = 108;
    pub(crate) const SHUFFLE_UP: i32 = 109;
    pub(crate) const SHUFFLE_XOR: i32 = 110;
    pub(crate) const SINE: i32 = 111;
    pub(crate) const SQUARE_ROOT: i32 = 112;
    pub(crate) const STORE: i32 = 113;
    pub(crate) const SUBTRACT: i32 = 114;
    pub(crate) const SWIZZLE_ADD: i32 = 115;
    pub(crate) const TEXTURE_SAMPLE: i32 = 116;
    pub(crate) const TEXTURE_QUERY_SAMPLES: i32 = 117;
    pub(crate) const TEXTURE_QUERY_SIZE: i32 = 118;
    pub(crate) const TRUNCATE: i32 = 119;
    pub(crate) const UNPACK_DOUBLE2X32: i32 = 120;
    pub(crate) const UNPACK_HALF2X16: i32 = 121;
    pub(crate) const VECTOR_EXTRACT: i32 = 122;
    pub(crate) const VOTE_ALL: i32 = 123;
    pub(crate) const VOTE_ALL_EQUAL: i32 = 124;
    pub(crate) const VOTE_ANY: i32 = 125;
    pub(crate) const MATRIX_MULTIPLY_ADD: i32 = 126;
    pub(crate) const SUBGROUP_BARRIER: i32 = 127;
    pub(crate) const MATRIX_LOAD: i32 = 128;
    pub(crate) const MATRIX_MOVE: i32 = 129;
    pub(crate) const RAY_QUERY_TRACE: i32 = 130;
    pub(crate) const SAM: i32 = 131;
    pub(crate) const RAM: i32 = 132;
    pub(crate) const HYPERBOLIC_TANGENT: i32 = 133;
    pub(crate) const QUAD_BROADCAST: i32 = 134;
    pub(crate) const QUAD_SWAP: i32 = 135;
    pub(crate) const TTU_STEP: i32 = 136;
    pub(crate) const RAY_QUERY_INIT: i32 = 137;
    pub(crate) const RAY_QUERY_PROCEED: i32 = 138;
    pub(crate) const RAY_QUERY_READ_HIT: i32 = 139;
    pub(crate) const RAY_QUERY_CONFIRM: i32 = 140;
    pub(crate) const RAY_QUERY_TERMINATE: i32 = 141;
    pub(crate) const COUNT: i32 = 142;
    pub(crate) const FP32: i32 = 65536;
    pub(crate) const FP64: i32 = 131072;
    pub(crate) const MASK: i32 = 65535;
}

// Pinned StorageKind ordinals used in the planner tables.
#[allow(dead_code)]
pub(crate) mod storage {
    pub(crate) const NONE: i32 = 0;
    pub(crate) const INPUT: i32 = 1;
    pub(crate) const INPUT_PER_PATCH: i32 = 2;
    pub(crate) const OUTPUT: i32 = 3;
    pub(crate) const OUTPUT_PER_PATCH: i32 = 4;
    pub(crate) const CONSTANT_BUFFER: i32 = 5;
    pub(crate) const STORAGE_BUFFER: i32 = 6;
    pub(crate) const LOCAL_MEMORY: i32 = 7;
    pub(crate) const SHARED_MEMORY: i32 = 8;
    pub(crate) const SHARED_MEMORY8: i32 = 9;
    pub(crate) const SHARED_MEMORY16: i32 = 10;
    pub(crate) const GLOBAL_MEMORY: i32 = 11;
    pub(crate) const GLOBAL_MEMORY_S8: i32 = 12;
    pub(crate) const GLOBAL_MEMORY_S16: i32 = 13;
    pub(crate) const GLOBAL_MEMORY_U8: i32 = 14;
    pub(crate) const GLOBAL_MEMORY_U16: i32 = 15;
    pub(crate) const GLOBAL_MEMORY_VECTOR: i32 = 16;
}

// Pinned IoVariable ordinals used in the planner tables.
#[allow(dead_code)]
pub(crate) mod io {
    pub(crate) const INVALID: i32 = 0;
    pub(crate) const BACK_COLOR_DIFFUSE: i32 = 1;
    pub(crate) const BACK_COLOR_SPECULAR: i32 = 2;
    pub(crate) const BASE_INSTANCE: i32 = 3;
    pub(crate) const BASE_VERTEX: i32 = 4;
    pub(crate) const CLIP_DISTANCE: i32 = 5;
    pub(crate) const CTA_ID: i32 = 6;
    pub(crate) const DRAW_INDEX: i32 = 7;
    pub(crate) const FOG_COORD: i32 = 8;
    pub(crate) const FRAGMENT_COORD: i32 = 9;
    pub(crate) const FRAGMENT_OUTPUT_COLOR: i32 = 10;
    pub(crate) const FRAGMENT_OUTPUT_DEPTH: i32 = 11;
    pub(crate) const FRONT_COLOR_DIFFUSE: i32 = 12;
    pub(crate) const FRONT_COLOR_SPECULAR: i32 = 13;
    pub(crate) const FRONT_FACING: i32 = 14;
    pub(crate) const GLOBAL_ID: i32 = 15;
    pub(crate) const INSTANCE_ID: i32 = 16;
    pub(crate) const INSTANCE_INDEX: i32 = 17;
    pub(crate) const INVOCATION_ID: i32 = 18;
    pub(crate) const LAYER: i32 = 19;
    pub(crate) const PATCH_VERTICES: i32 = 20;
    pub(crate) const POINT_COORD: i32 = 21;
    pub(crate) const POINT_SIZE: i32 = 22;
    pub(crate) const POSITION: i32 = 23;
    pub(crate) const PRIMITIVE_ID: i32 = 24;
    pub(crate) const SAMPLE_ID: i32 = 25;
    pub(crate) const SUBGROUP_EQ_MASK: i32 = 26;
    pub(crate) const SUBGROUP_GE_MASK: i32 = 27;
    pub(crate) const SUBGROUP_GT_MASK: i32 = 28;
    pub(crate) const SUBGROUP_LANE_ID: i32 = 29;
    pub(crate) const SUBGROUP_LE_MASK: i32 = 30;
    pub(crate) const SUBGROUP_LT_MASK: i32 = 31;
    pub(crate) const TESSELLATION_COORD: i32 = 32;
    pub(crate) const TESSELLATION_LEVEL_INNER: i32 = 33;
    pub(crate) const TESSELLATION_LEVEL_OUTER: i32 = 34;
    pub(crate) const TEXTURE_COORD: i32 = 35;
    pub(crate) const THREAD_ID: i32 = 36;
    pub(crate) const THREAD_KILL: i32 = 37;
    pub(crate) const USER_DEFINED: i32 = 38;
    pub(crate) const VERTEX_ID: i32 = 39;
    pub(crate) const VERTEX_INDEX: i32 = 40;
    pub(crate) const VIEWPORT_INDEX: i32 = 41;
    pub(crate) const VIEWPORT_MASK: i32 = 42;
    pub(crate) const HELPER_INVOCATION: i32 = 43;
    pub(crate) const BARY_COORD: i32 = 44;
    pub(crate) const BARY_COORD_NO_PERSP: i32 = 45;
    pub(crate) const DIRECT_CBE_ADDRESS_LOW: i32 = 46;
    pub(crate) const DIRECT_CBE_ADDRESS_HIGH: i32 = 47;
    pub(crate) const ISBE_OUTPUT: i32 = 48;
    pub(crate) const USER_DEFINED_PER_VERTEX: i32 = 49;
    pub(crate) const SAMPLE_MASK_IN: i32 = 50;
    pub(crate) fn name(id: i32) -> &'static str {
        const NAMES: &[&str] = &[
            "Invalid",
            "BackColorDiffuse",
            "BackColorSpecular",
            "BaseInstance",
            "BaseVertex",
            "ClipDistance",
            "CtaId",
            "DrawIndex",
            "FogCoord",
            "FragmentCoord",
            "FragmentOutputColor",
            "FragmentOutputDepth",
            "FrontColorDiffuse",
            "FrontColorSpecular",
            "FrontFacing",
            "GlobalId",
            "InstanceId",
            "InstanceIndex",
            "InvocationId",
            "Layer",
            "PatchVertices",
            "PointCoord",
            "PointSize",
            "Position",
            "PrimitiveId",
            "SampleId",
            "SubgroupEqMask",
            "SubgroupGeMask",
            "SubgroupGtMask",
            "SubgroupLaneId",
            "SubgroupLeMask",
            "SubgroupLtMask",
            "TessellationCoord",
            "TessellationLevelInner",
            "TessellationLevelOuter",
            "TextureCoord",
            "ThreadId",
            "ThreadKill",
            "UserDefined",
            "VertexId",
            "VertexIndex",
            "ViewportIndex",
            "ViewportMask",
            "HelperInvocation",
            "BaryCoord",
            "BaryCoordNoPersp",
            "DirectCbeAddressLow",
            "DirectCbeAddressHigh",
            "IsbeOutput",
            "UserDefinedPerVertex",
            "SampleMaskIn",
        ];
        NAMES.get(id as usize).copied().unwrap_or("Invalid")
    }
}

#[derive(Clone, Copy, Debug, Default, Hash, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum V {
    Const(i32),
    /// (register index, register bank)
    Reg(i32, i32),
    /// (constant buffer slot, word index)
    Cbuf(i32, i32),
    Local(i32),
    Label(i32),
    Arg(i32),
    #[default]
    Undef,
}

impl V {
    pub(crate) fn constant(self) -> Option<i32> {
        match self {
            Self::Const(n) => Some(n),
            _ => None,
        }
    }
}

pub(crate) fn reg(index: i32, kind: i32) -> V {
    match (kind, index) {
        (1, 255) | (3, 63) => V::Const(0),
        (2 | 4, 7) => V::Const(-1),
        _ => V::Reg(index, kind),
    }
}

pub(crate) fn gpr(index: i32) -> V {
    reg(index, 1)
}
pub(crate) fn pred(index: i32) -> V {
    reg(index, 2)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Texture {
    pub(crate) ty: i32,
    pub(crate) format: i32,
    pub(crate) flags: i32,
    pub(crate) set: i32,
    pub(crate) binding: i32,
    pub(crate) cbuf_slot: i32,
    pub(crate) handle: i32,
    pub(crate) sampler_set: i32,
    pub(crate) sampler_binding: i32,
}

impl Default for Texture {
    fn default() -> Self {
        Self {
            ty: 0,
            format: 0,
            flags: 0,
            set: 0,
            binding: 0,
            cbuf_slot: -1,
            handle: 0,
            sampler_set: -1,
            sampler_binding: -1,
        }
    }
}

/// Destinations include control-flow labels and output arguments. Sources
/// never include aliased output arguments so the register pass can always
/// process reads before writes, even for helpers with several outputs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Inst {
    pub(crate) op: i32,
    pub(crate) storage: i32,
    pub(crate) src: Vec<V>,
    pub(crate) dst: Vec<V>,
    pub(crate) index: i32,
    pub(crate) tex: Option<Texture>,
    pub(crate) count: i32,
    pub(crate) group: i32,
    pub(crate) lane: i32,
    pub(crate) coherent: bool,
    pub(crate) fmul_rz_flags: i32,
    pub(crate) force_precise: bool,
    pub(crate) phi: Vec<V>,
}

impl Inst {
    pub(crate) fn new(op: i32, dst: impl Into<Vec<V>>, src: impl Into<Vec<V>>) -> Self {
        Self {
            op,
            dst: dst.into(),
            src: src.into(),
            ..Self::default()
        }
    }
    pub(crate) fn base(&self) -> i32 {
        self.op & op::MASK
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Function {
    pub(crate) id: i32,
    pub(crate) name: String,
    pub(crate) args: i32,
    pub(crate) outputs: i32,
    pub(crate) returns: bool,
    pub(crate) ops: Vec<Inst>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Context {
    pub(crate) job: serde_json::Value,
    pub(crate) defs: crate::stage::Stage,
    pub(crate) resources: crate::resources::Resources,
    pub(crate) queries: crate::cli::Queries,
    pub(crate) rt: Option<crate::ray::Program>,
    pub(crate) geometry: crate::geometry::Reservations,
    pub(crate) shards: Vec<crate::cli::Shard>,
    pub(crate) notes: Vec<String>,
    pub(crate) functions: Vec<Function>,
    /// Scratch for emission of one function. Drained after each replay.
    pub(crate) ops: Vec<Inst>,
    pub(crate) features: i32,
    pub(crate) indexing: i32,
    pub(crate) explicit_inputs: u32,
    pub(crate) outputs: i32,
    pub(crate) clip_distances: u8,
    pub(crate) c1: Vec<u8>,
    pub(crate) ampere: bool,
    pub(crate) amp_ranges: Option<Vec<i32>>,
    pub(crate) amp_banks: Option<u32>,
    pub(crate) amp_bank_refs: Vec<(i32, i32)>,
    pub(crate) global_vector_groups: i32,
    pub(crate) softfloat64: bool,
    pub(crate) frag_out_map: i32,
    pub(crate) uses_frag_coord: bool,
    pub(crate) geometry_stride: i32,
    pub(crate) first_stores: Vec<(i32, i32, i32)>,
    pub(crate) next_local: i32,
    pub(crate) next_label: i32,
    pub(crate) next_helper: i32,
}

impl Context {
    pub(crate) fn local(&mut self) -> V {
        self.next_local += 1;
        V::Local(self.next_local)
    }

    pub(crate) fn label(&mut self) -> V {
        self.next_label += 1;
        V::Label(self.next_label)
    }

    /// Decoded functions have nonnegative IDs, -1 means missing in the planners.
    pub(crate) fn function_id(&mut self) -> i32 {
        self.next_helper -= 1;
        self.next_helper - 1
    }

    pub(crate) fn push(&mut self, mut inst: Inst) {
        // Writes to PT and RZ have no observable register result. Retain
        // effectful operations and the original tuple arity for later passes.
        if inst.op == op::COPY && matches!(inst.dst.first(), Some(V::Const(_))) {
            return;
        }
        for dest in &mut inst.dst {
            if matches!(dest, V::Const(_)) {
                *dest = self.local();
            }
        }
        self.ops.push(inst);
    }

    pub(crate) fn add(&mut self, op: i32, src: impl Into<Vec<V>>) -> V {
        let dst = self.local();
        self.write(op, [dst], src);
        dst
    }

    pub(crate) fn copy(&mut self, dst: V, src: V) {
        if !matches!(dst, V::Const(_)) {
            self.write(op::COPY, [dst], [src]);
        }
    }

    pub(crate) fn load(&mut self, storage: i32, src: impl Into<Vec<V>>) -> V {
        let dst = self.local();
        self.push(Inst {
            storage,
            ..Inst::new(op::LOAD, [dst], src)
        });
        dst
    }

    pub(crate) fn store(&mut self, storage: i32, src: impl Into<Vec<V>>) {
        self.push(Inst {
            storage,
            ..Inst::new(op::STORE, [], src)
        });
    }

    pub(crate) fn write(&mut self, op: i32, dst: impl Into<Vec<V>>, src: impl Into<Vec<V>>) {
        self.push(Inst::new(op, dst, src));
    }

    pub(crate) fn note(&mut self, message: impl Into<String>) {
        self.notes.push(format!("translator: {}", message.into()));
    }
}
