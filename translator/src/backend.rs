// SPDX-License-Identifier: MIT
//! Deterministic SPIR-V 1.3 generation from shader IR.
//! Adapted from Ryujinx.Graphics.Shader/CodeGen/Spirv/{SpirvGenerator,CodeGenContext}.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

mod alu;
mod flow;
mod image;
mod io;
mod memory;
mod module;
mod ray;
#[cfg(test)]
mod tests;
mod values;

use crate::ir::*;
use anyhow::{Context as _, Result, anyhow, bail, ensure};
pub(crate) use io::io_notes;
use module::Module;
use std::collections::HashMap;

// AggregateType, shared with the instruction and descriptor planners.
const VOID: i32 = 1;
const BOOL: i32 = 2;
const F32: i32 = 3;
const F64: i32 = 4;
const S32: i32 = 5;
const U32: i32 = 6;
const V2: i32 = 1 << 8;
#[cfg(test)]
const V3: i32 = 2 << 8;
const V4: i32 = 3 << 8;

#[derive(Clone, Copy)]
struct Signature {
    id: u32,
    ty: u32,
    result: u32,
    parameter: u32,
    inputs: usize,
    outputs: usize,
    returns: bool,
}

struct Backend<'a> {
    ctx: &'a Context,
    m: Module,
    io: io::Io,
    mem: memory::Memory,
    images: image::Images,
    ray: ray::Ray,
    interfaces: Vec<u32>,
    main: u32,
    signatures: HashMap<i32, Signature>,
    returns: bool,
    reduced: bool,
    debug: bool,
    values: values::Values,
}

pub(crate) fn emit(ctx: &Context) -> Result<Vec<u32>> {
    let mut b = Backend::new(ctx);
    // RT shard linking relies on the same numeric IDs for private state
    // and buffer structs even when a shard accesses different builtins.
    b.declare_ray()?;
    b.declare_memory()?;
    b.declare_images()?;
    b.modes()?;

    // Reserve function IDs up front. Helper calls are forward references
    // and the shader's own function IDs need not be dense or positive.
    for function in &ctx.functions {
        b.signature(function)?;
    }
    ensure!(b.signatures.contains_key(&0), "Missing shader entry point");
    for function in &ctx.functions {
        b.function(function)
            .with_context(|| format!("Emitting function {}", function.id))?;
    }
    b.sparse_helpers()?;
    let model = match ctx.defs.stage {
        0 => 5, // GLCompute
        1..=5 => (ctx.defs.stage - 1) as u32,
        other => bail!("Invalid shader stage {other}"),
    };
    b.m.entry(model, b.main, &b.interfaces);
    b.m.finish()
}

impl<'a> Backend<'a> {
    fn new(ctx: &'a Context) -> Self {
        let mut m = Module::default();
        let main = m.id();
        Self {
            ctx,
            m,
            io: io::Io::default(),
            mem: memory::Memory::default(),
            images: image::Images::default(),
            ray: ray::Ray::default(),
            interfaces: Vec::new(),
            main,
            signatures: HashMap::with_capacity(ctx.functions.len()),
            returns: false,
            reduced: ctx.job["reduced"] == true,
            debug: ctx.job["debug"] != false,
            values: values::Values::new(&ctx.functions),
        }
    }

    fn op(&mut self, opcode: u32, ty: i32, args: &[u32]) -> u32 {
        let result = self.m.ty(ty);
        self.m.result(opcode, result, args)
    }

    fn ptr_ty(&mut self, storage: u32, type_id: u32) -> u32 {
        self.m.decl(32, &[storage, type_id])
    }

    fn pointer(&mut self, base: u32, storage: u32, ty: i32, indices: &[u32]) -> u32 {
        if indices.is_empty() {
            return base;
        }
        let element = self.m.ty(ty);
        let ptr = self.ptr_ty(storage, element);
        let mut operands = [0; 8];
        operands[0] = base;
        operands[1..=indices.len()].copy_from_slice(indices);
        self.m.result(65, ptr, &operands[..=indices.len()])
    }

    fn signature(&mut self, f: &Function) -> Result<()> {
        // SPIR-V limits function types to 65535 words including the
        // instruction word, result ID and return type.
        let count = f
            .args
            .checked_add(f.outputs)
            .context("Invalid function arity")?;
        ensure!(
            f.args >= 0 && f.outputs >= 0 && count <= 65532,
            "Invalid function arity"
        );
        ensure!(
            f.id != 0 || (count == 0 && !f.returns),
            "Invalid shader entry signature"
        );
        let result = self.m.ty(if f.returns { S32 } else { VOID });
        let parameter = if count == 0 {
            0
        } else {
            let ty = self.m.ty(S32);
            self.ptr_ty(7, ty)
        };
        let mut fields = vec![parameter; count as usize + 1];
        fields[0] = result;
        let ty = self.m.decl(33, &fields);
        let id = if f.id == 0 { self.main } else { self.m.id() };
        if f.name.starts_with("dmsh_") {
            // The Metal shader rewrites identify these helpers by name.
            self.m.name(id, &f.name);
        }
        let signature = Signature {
            id,
            ty,
            result,
            parameter,
            inputs: f.args as usize,
            outputs: f.outputs as usize,
            returns: f.returns,
        };
        ensure!(
            self.signatures.insert(f.id, signature).is_none(),
            "Duplicate function {}",
            f.id
        );
        Ok(())
    }

    fn function(&mut self, f: &Function) -> Result<()> {
        let sig = self.signatures[&f.id];
        self.returns = sig.returns;
        self.values.start(&f.ops, self.debug);
        self.m.emit(54, &[sig.result, sig.id, 0, sig.ty]);
        for _ in 0..sig.inputs + sig.outputs {
            let ptr = self.m.result(55, sig.parameter, &[]);
            self.values.args.push(ptr);
        }
        let label = self.m.id();
        self.m.emit(248, &[label]);
        self.declare_ray_locals();
        self.body(&f.ops)?;
        self.m.emit(56, &[]);
        Ok(())
    }

    fn call(&mut self, inst: &Inst) -> Result<()> {
        let Some((&V::Const(key), args)) = inst.src.split_first() else {
            bail!("Missing direct call target")
        };
        let sig = *self
            .signatures
            .get(&key)
            .with_context(|| format!("Unknown function {key}"))?;
        let result = usize::from(sig.returns);
        ensure!(
            key != 0 && args.len() == sig.inputs && inst.dst.len() == sig.outputs + result,
            "Invalid call to {key} ({} inputs and {} destinations)",
            args.len(),
            inst.dst.len()
        );

        // The Metal rewrites expect distinct thread references for both
        // input and output arguments. Copy in before the call and copy out
        // only after every input has been read, including aliased registers.
        let mut params = Vec::with_capacity(1 + sig.inputs + sig.outputs);
        params.push(sig.id);
        for &arg in args {
            let value = self.get(arg, S32)?;
            let ptr = self.m.variable(sig.parameter, None);
            self.m.emit(62, &[ptr, value]);
            params.push(ptr);
        }
        for _ in 0..sig.outputs {
            params.push(self.m.variable(sig.parameter, None));
        }
        let value = self.m.result(57, sig.result, &params);
        if sig.returns {
            self.put(inst.dst[0], S32, value)?;
        }
        for (&dst, &ptr) in inst.dst[result..].iter().zip(&params[1 + sig.inputs..]) {
            if !self.values.bind_output(dst, ptr) {
                let value = self.op(61, S32, &[ptr]);
                self.put(dst, S32, value)?;
            }
        }
        Ok(())
    }

    fn return_op(&mut self, inst: Option<&Inst>) -> Result<()> {
        match (self.returns, inst.map_or(&[][..], |i| i.src.as_slice())) {
            (true, [source]) => {
                let value = self.get(*source, S32)?;
                self.m.emit(254, &[value]);
            }
            (false, []) => self.m.emit(253, &[]),
            // All arms may return explicitly, leaving an unreachable merge
            // block. It still requires a terminator in a non-void function.
            (true, []) if inst.is_none() => self.m.emit(255, &[]),
            _ => bail!("Return type does not match function"),
        }
        Ok(())
    }

    fn instruction(&mut self, inst: &Inst) -> Result<()> {
        self.observe_float(inst);
        match inst.base() {
            op::COMMENT => Ok(()),
            op::COPY => {
                let [src] = inst.src.as_slice() else {
                    bail!("Invalid copy")
                };
                let (id, ty) = self.get_typed(*src)?;
                self.store_result(inst, ty, id)
            }
            op::CALL => self.call(inst),
            op::LOAD | op::STORE
                if (storage::INPUT..=storage::OUTPUT_PER_PATCH).contains(&inst.storage) =>
            {
                self.io_op(inst)
            }
            op::LOAD | op::STORE | op::ATOMIC_ADD..=op::ATOMIC_XOR => self.memory(inst),
            op::IMAGE_LOAD..=op::IMAGE_ATOMIC
            | op::LOD
            | op::TEXTURE_SAMPLE..=op::TEXTURE_QUERY_SIZE => self.texture(inst),
            op::RAY_QUERY_TRACE | op::TTU_STEP..=op::RAY_QUERY_TERMINATE => self.ray_op(inst),
            _ => self.alu(inst),
        }
    }
}
