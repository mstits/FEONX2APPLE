// SPDX-License-Identifier: MIT
//! SPIR-V ray-query declarations and emission. Adapted from
//! Ryujinx.Graphics.Shader/CodeGen/Spirv/{Declarations,RayQuery}.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;
use crate::spv_ray as plan;

const UNIFORM_CONSTANT: u32 = 0;
const UNIFORM: u32 = 2;
const PRIVATE: u32 = 6;
const FUNCTION: u32 = 7;
const TYPE_RAY_QUERY: u32 = 4472;
const TYPE_ACCELERATION_STRUCTURE: u32 = 5341;

#[derive(Default)]
pub(super) struct Ray {
    scene: u32,
    query: u32,
    slots: Vec<i32>,
    structures: [u32; 32],
    steps: Vec<plan::Step>,
    ids: Vec<u32>,
}

fn plan_error(code: i32) -> anyhow::Error {
    anyhow!(match code {
        -1 => "RayQueryTrace requires a scene and a 22-word private hit context.",
        -2 => "RayQueryInit requires a scene and 10 ray parameters.",
        -3 => "RayQueryProceed requires a 22-word private hit context.",
        -4 => "RayQueryReadHit requires a 22-word private hit context and scope 0/1.",
        -7 => "TtuStep requires a 48-word private ttu_state array and c[0] binding.",
        -8 => "TtuStep requires at least one acceleration structure binding.",
        _ => "Invalid ray query plan.",
    })
}

impl Backend<'_> {
    fn declare_structure(&mut self, name: &str, binding: i32) -> Result<u32> {
        let ty = self.m.decl(TYPE_ACCELERATION_STRUCTURE, &[]);
        let ptr = self.ptr_ty(UNIFORM_CONSTANT, ty);
        let variable = self.m.global(ptr, UNIFORM_CONSTANT);
        self.m.decorate(variable, 34, &[0]); // DescriptorSet
        self.m.decorate(variable, 33, &[binding.try_into()?]);
        self.m.name(variable, name);
        Ok(variable)
    }

    pub(super) fn declare_ray(&mut self) -> Result<()> {
        let resources = &self.ctx.resources;
        let structures = &resources.acceleration_structures;
        if resources.ray_query_binding.is_none() && structures.is_empty() {
            return Ok(());
        }
        self.m.cap(4472); // RayQueryKHR
        self.m.extension("SPV_KHR_ray_query");
        if let Some(binding) = resources.ray_query_binding {
            self.ray.scene = self.declare_structure("rt_scene", binding)?;
        }
        if !structures.is_empty() {
            let ty = self.m.decl(TYPE_RAY_QUERY, &[]);
            let ptr = self.ptr_ty(PRIVATE, ty);
            self.ray.query = self.m.global(ptr, PRIVATE);
            self.m.name(self.ray.query, "ttu_rq");

            // ShaderProperties uses a sorted slot dictionary. TLAS address
            // comparisons follow slot order, with the highest as the default,
            // even when the shader allocated its bindings in another order.
            for (&slot, (binding, name)) in structures {
                ensure!((0..32).contains(&slot), "Invalid TTU slot {slot}");
                self.ray.structures[slot as usize] = self.declare_structure(name, *binding)?;
                self.ray.slots.push(slot);
            }
        }
        Ok(())
    }

    pub(super) fn declare_ray_locals(&mut self) {
        if self.ray.scene != 0 {
            // Inline TTU queries need Private storage across calls. Native RT
            // callees each require a fresh query to preserve in-flight traces.
            let ty = self.m.decl(TYPE_RAY_QUERY, &[]);
            let ptr = self.ptr_ty(FUNCTION, ty);
            self.ray.query = self.m.variable(ptr, None);
        }
    }

    pub(super) fn ray_op(&mut self, inst: &Inst) -> Result<()> {
        let kind = match inst.base() {
            op::RAY_QUERY_TRACE => 0,
            op::TTU_STEP => 6,
            op @ op::RAY_QUERY_INIT..=op::RAY_QUERY_TERMINATE => op - op::RAY_QUERY_INIT + 1,
            op => bail!("Unknown ray query operation {op}"),
        };
        let (memory, words) = match (kind, inst.src.first()) {
            (0 | 2 | 3 | 6, Some(V::Const(id))) => {
                self.private_array(*id).map_err(|_| plan_error(-1 - kind))?
            }
            _ => (0, 0),
        };
        let operand = inst.src.get(1).copied().and_then(V::constant);
        let flags = i32::from(self.ray.scene != 0)
            | (i32::from(self.ray.query != 0) << 1)
            | (i32::from(operand.is_some()) << 2);
        plan::plan(
            kind,
            inst.src.len().try_into()?,
            words,
            operand.unwrap_or_default(),
            flags,
            &self.ray.slots,
            &mut self.ray.steps,
        )
        .map_err(plan_error)?;
        ensure!(self.ray.query != 0, "Ray query variable missing");
        self.write_ray_steps(inst, memory, operand)
    }

    fn write_ray_steps(&mut self, inst: &Inst, memory: u32, operand: Option<i32>) -> Result<()> {
        let count = self.ray.steps.len();
        self.ray.ids.clear();
        self.ray.ids.reserve(count + 1);
        self.ray.ids.push(0);
        let mut nested_selection = false;
        for i in 0..count {
            let plan::Step { opcode, args } = self.ray.steps[i];
            let [a, b, c, d, ..] = args;
            // Row references come exclusively from the planner. Zero is
            // reserved for missing operands and instructions without results.
            let id = |index: i32| self.ray.ids[index as usize];
            let value = match opcode {
                plan::U32 => self.m.ty(U32),
                plan::F32 => self.m.ty(F32),
                plan::BOOL => self.m.ty(BOOL),
                plan::S32 => self.m.ty(S32),
                plan::VECTOR => self.m.decl(23, &[id(a), b as u32]),
                plan::MATRIX => self.m.decl(24, &[id(a), b as u32]),
                plan::POINTER => self.ptr_ty(if b == 0 { PRIVATE } else { UNIFORM }, id(a)),
                plan::ACCEL_TYPE => self.m.decl(TYPE_ACCELERATION_STRUCTURE, &[]),
                plan::INT | plan::UINT => self.m.literal(id(a), b as u32),
                plan::LOCAL => memory,
                plan::QUERY => self.ray.query,
                plan::SCENE => self.ray.scene,
                plan::SOURCE => self.get(inst.src[a as usize], b)?,
                plan::LABEL => self.m.id(),
                plan::ADD_LABEL => {
                    self.m.emit(248, &[id(a)]);
                    0
                }
                plan::SELECTION => {
                    self.m.emit(247, &[id(a), 0]);
                    0
                }
                plan::LOOP => {
                    self.m.emit(246, &[id(a), id(b), 0]);
                    // TTU has two branches *inside* the loop, for a candidate
                    // and a completed traversal. Give them a selection header
                    // of their own so OpLoopMerge directly precedes a branch.
                    // A trace instead exits the loop on the false edge.
                    if self.ray.steps[i + 1].opcode == plan::PROCEED {
                        let header = self.m.id();
                        self.m.emit(249, &[header]);
                        self.m.emit(248, &[header]);
                        nested_selection = true;
                    }
                    0
                }
                plan::EXTRACT => self.m.result(81, id(a), &[id(b), c as u32]),
                plan::ELEMENT => self.m.result(81, id(a), &[id(b), c as u32, d as u32]),
                plan::STRUCTURE => self.ray.structures[a as usize],
                plan::C0 => self.cbuf_ptr(operand.context("Missing TTU c[0] binding")?)?,
                plan::INIT => {
                    let mut sources = [0; 8];
                    sources[0] = self.ray.query;
                    sources[1..].copy_from_slice(&args.map(id));
                    self.m.emit(opcode as u32, &sources);
                    0
                }
                op if op > 0 => {
                    if nested_selection && op == plan::CONDITIONAL {
                        self.m.emit(247, &[id(d), 0]);
                        nested_selection = false;
                    }
                    let mut sources = [0; 4];
                    let mut length = 0;
                    for &index in &args[1..5] {
                        if index == 0 {
                            break;
                        }
                        sources[length] = id(index);
                        length += 1;
                    }
                    if a == 0 {
                        self.m.emit(op as u32, &sources[..length]);
                        0
                    } else {
                        self.m.result(op as u32, id(a), &sources[..length])
                    }
                }
                step => bail!("Unknown ray query step {step}"),
            };
            self.ray.ids.push(value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instructions(words: &[u32]) -> Vec<&[u32]> {
        let mut body = &words[5..];
        let mut ops = Vec::new();
        while let Some(&tag) = body.first() {
            let n = (tag >> 16) as usize;
            assert_ne!(n, 0);
            let (op, tail) = body.split_at(n);
            ops.push(op);
            body = tail;
        }
        ops
    }

    fn main_function(ops: Vec<Inst>) -> Function {
        Function {
            ops,
            ..Function::default()
        }
    }

    #[test]
    fn ttu_orders_slots_and_structures_the_candidate_loop() {
        for seed in 0..256 {
            let mut code = Vec::new();
            let mut ampere = |lo: u64, hi: u64| {
                code.extend((lo | 7 << 12).to_le_bytes());
                code.extend((hi | 0x000f_ea00_0000_0000).to_le_bytes());
            };
            let mut expected = [0; 32];
            ampere(0x3d0, 0); // TTUOPEN
            for i in 0..=seed % 32 {
                // Odd strides permute the 32 slots, including cases where
                // the highest slot gets a low binding number. Read each
                // TLAS address pair from the NVN2 compute parameter block.
                let slot = (seed + i * (1 + 2 * (seed / 32))) % 32;
                expected[slot as usize] = i as u32 + 1;
                let offset = 16 + 8 * slot as u64;
                ampere(0xa02 | offset << 38, 0xf00);
                ampere(0xa02 | 1 << 16 | (offset + 4) << 38, 0xf00);
            }
            ampere(0x3d1 | 255 << 32 | 0x200 << 40, 0); // TTUST root
            ampere(0x3d3, 0); // TTUGO
            ampere(0x94d, 7 << 23); // EXIT
            let job = serde_json::json!({
                "stage": "cs", "arch": "sm86", "local": [1 + seed % 8, 1, 1],
                "nvn2_cs": [0, 0, 0, 272, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            });
            let (ctx, module) = crate::translate(&job, &code, Default::default(), false).unwrap();
            assert_eq!(ctx.resources.constant_binding(0), Some(2 + seed % 32));
            assert!(ctx.notes.is_empty());
            let ops = instructions(&module);
            let mut bindings = HashMap::new();
            let mut accel = 0;
            let mut loads = Vec::new();
            let mut declared = Vec::new();
            let mut initializations = 0;
            let mut loops = 0;
            for (i, row) in ops.iter().enumerate() {
                match row[0] & 0xffff {
                    71 if row[2] == 33 => {
                        bindings.insert(row[1], row[3]);
                    }
                    TYPE_ACCELERATION_STRUCTURE => accel = row[1],
                    59 => {
                        if let Some(&binding) = bindings.get(&row[2])
                            && binding != 0
                        {
                            declared.push(binding);
                        }
                    }
                    61 if row[1] == accel => loads.push(bindings[&row[3]]),
                    4473 => initializations += 1,
                    246 => {
                        loops += 1;
                        // The header's unconditional branch enters a fresh
                        // selection. A candidate either exits or continues.
                        assert_eq!(ops[i + 1][0] & 0xffff, 249);
                        assert_eq!(ops[i + 1][1], ops[i + 2][1]);
                        assert_eq!(ops[i + 2][0] & 0xffff, 248);
                        assert_eq!(ops[i + 3][0] & 0xffff, 4477);
                        assert_eq!(ops[i + 4][0] & 0xffff, 247);
                        assert_eq!(ops[i + 4][1], ops[i + 5][3]);
                    }
                    247 => assert_eq!(ops[i + 1][0] & 0xffff, 250),
                    _ => {}
                }
            }
            assert_eq!(loops, 1);
            assert_eq!(initializations, loads.len());
            // SPIRV-Cross assigns argument-buffer IDs in declaration order.
            // The c[0] address table must follow all TLAS declarations.
            assert_eq!(declared.pop(), Some((2 + seed % 32) as u32));
            assert_eq!(declared, loads);
            assert!(
                loads
                    .into_iter()
                    .eq(expected.into_iter().filter(|&b| b != 0))
            );
        }
    }

    #[test]
    fn rt_scopes_and_distinct_callee_queries() {
        for seed in 0..256 {
            let mut ctx = Context::default();
            ctx.defs.local = [1, 1, 1];
            let [_, hit, _] = ctx.resources.ray(64);
            let words = 22 + (seed / 2) % 15;
            let scope = seed % 2;
            ctx.resources.locals[hit as usize].words = words;
            let mut params = [V::Const(0); 10];
            params[0] = V::Const(1);
            params[1] = V::Const(seed);
            let memory = V::Const(hit);
            ctx.functions.push(main_function(vec![
                Inst::new(op::RAY_QUERY_INIT, [], params),
                Inst::new(op::CALL, [], [V::Const(1)]),
                Inst::new(op::RAY_QUERY_PROCEED, [], [memory]),
                Inst::new(op::RAY_QUERY_READ_HIT, [], [memory, V::Const(scope)]),
                Inst::new(op::RAY_QUERY_CONFIRM, [], []),
                Inst::new(op::RAY_QUERY_TERMINATE, [], []),
                Inst::new(op::RETURN, [], []),
            ]));
            let mut trace = vec![memory];
            trace.extend(params);
            ctx.functions.push(Function {
                id: 1,
                name: "trace".into(),
                ops: vec![
                    Inst::new(op::RAY_QUERY_TRACE, [], trace),
                    Inst::new(op::RETURN, [], []),
                ],
                ..Function::default()
            });
            let module = emit(&ctx).unwrap();
            let ops = instructions(&module);
            let mut queries = Vec::new();
            let mut transforms = [0; 2];
            for row in ops {
                match row[0] & 0xffff {
                    4473 => queries.push(row[1]),
                    4474 | 4476 => assert_eq!(queries.last(), Some(&row[1])),
                    4477 | 4479 | 6018..=6025 => assert_eq!(queries.last(), Some(&row[3])),
                    6031 => transforms[0] += 1,
                    6032 => transforms[1] += 1,
                    _ => {}
                }
            }
            assert_eq!(queries.len(), 2);
            assert_ne!(queries[0], queries[1]);
            assert_eq!(transforms, [i32::from(words >= 34) * scope, 1 + scope]);
        }
    }
}
