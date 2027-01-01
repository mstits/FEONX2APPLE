// SPDX-License-Identifier: MIT
//! Descriptor declarations and typed texture, storage-image and query instructions.
//! Derived from Ryujinx.Graphics.Shader/CodeGen/Spirv/{Declarations,Instructions}.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;
use crate::{spv_image as img, spv_resources as resource, spv_sample as sample};
use std::collections::HashSet;

const UNIFORM_CONSTANT: u32 = 0;
const IMAGE_STORAGE: u32 = 11;
const FRAGMENT: i32 = 5;

#[derive(Clone, Copy)]
struct Declaration {
    image: u32, // OpTypeImage or OpTypeSampler
    sampled: u32,
    element_ptr: u32,
    variable: u32,
    indexed: bool,
    ty: i32,
    component: i32,
    bias: i32,
    row_width: i32,
}

#[derive(Default)]
pub(super) struct Images {
    declarations: HashMap<(bool, i32, i32), Declaration>,
    block: u32,
    non_nan: HashSet<V>,
    // SPIR-V IDs already encode the definition of each source, including
    // reassignments done to the same register within the same basic block.
    sanitized: HashMap<(u8, [u32; 4]), u32>,
}

impl Images {
    fn get(&self, image: bool, set: i32, binding: i32) -> Result<Declaration> {
        self.declarations
            .get(&(image, set, binding))
            .copied()
            .with_context(|| {
                format!(
                    "Missing {} declaration at set {set}, binding {binding}",
                    if image { "image" } else { "texture" }
                )
            })
    }

    fn begin_block(&mut self, block: u32) {
        if self.block != block {
            self.block = block;
            self.non_nan.clear();
            self.sanitized.clear();
        }
    }

    fn is_non_nan(&self, value: V) -> bool {
        match value {
            V::Const(bits) => !f32::from_bits(bits as u32).is_nan(),
            V::Local(_) => self.non_nan.contains(&value),
            _ => false,
        }
    }

    fn observe(&mut self, inst: &Inst) {
        if !inst.dst.iter().any(|v| matches!(v, V::Local(_))) {
            return;
        }
        let bound = |i| match inst.src.get(i) {
            Some(&V::Const(n)) => n as u32,
            _ => f32::NAN.to_bits(),
        };
        let proof = if inst.op == op::COPY {
            1
        } else {
            sample::feo_ryu_spv_proof(inst.op as u32, bound(1), bound(2))
        };
        let known = proof >= 0
            && inst.dst.len() == 1
            && (0..3).all(|n| {
                proof & (1 << n) == 0 || inst.src.get(n).is_some_and(|&v| self.is_non_nan(v))
            });
        for &dst in &inst.dst {
            if let V::Local(_) = dst {
                if known {
                    self.non_nan.insert(dst);
                } else {
                    self.non_nan.remove(&dst);
                }
            }
        }
    }
}

impl Backend<'_> {
    pub(super) fn observe_float(&mut self, inst: &Inst) {
        if self.ctx.resources.textures.is_empty() {
            return;
        }
        self.images.begin_block(self.m.label_id());
        self.images.observe(inst);
    }

    pub(super) fn declare_images(&mut self) -> Result<()> {
        let resources = &self.ctx.resources;
        let descriptors = || {
            resources
                .textures
                .iter()
                .map(|t| (false, t))
                .chain(resources.images.iter().map(|t| (true, t)))
        };
        let mut rows: Vec<_> = descriptors()
            .map(|(image, t)| resource::Descriptor {
                kind: if image {
                    resource::IMAGE
                } else {
                    resource::TEXTURE
                },
                set: t.set,
                sampler: t.declared_type,
                format: t.format,
                flags: t.declared_flags,
                length: t.array,
                separate: i32::from(t.separate),
                ..Default::default()
            })
            .collect();
        resource::plan_resources(&mut rows, 1, true);
        for ((storage, t), row) in descriptors().zip(rows) {
            let p = row.plan;
            if p.selection == resource::INVALID_FORMAT {
                bail!("Invalid texture format {}", t.format);
            }
            ensure!(p.selection > 0, "Invalid sampler type {}", t.declared_type);
            ensure!(t.array >= 0, "Negative descriptor array length {}", t.array);
            let (image, sampled) = if p.selection == resource::SAMPLER {
                let sampler = self.m.decl(26, &[]);
                (sampler, sampler)
            } else {
                self.image_capabilities(&p);
                let component = self.m.ty(p.component);
                let image = self.m.decl(
                    25,
                    &[
                        component,
                        p.dimension as u32,
                        p.depth as u32,
                        p.arrayed as u32,
                        p.multisample as u32,
                        p.sampled as u32,
                        p.format as u32,
                    ],
                );
                let sampled = if p.selection == resource::STORAGE_IMAGE {
                    0
                } else {
                    self.m.decl(27, &[image])
                };
                (image, sampled)
            };
            let element = if p.selection == resource::COMBINED {
                sampled
            } else {
                image
            };
            let element_ptr = self.ptr_ty(UNIFORM_CONSTANT, element);
            let pointer = if p.array == 0 {
                element_ptr
            } else {
                self.m.cap(if storage { 31 } else { 29 });
                let array = if p.array == 1 {
                    self.m.extension("SPV_EXT_descriptor_indexing");
                    self.m.cap(5302); // RuntimeDescriptorArray
                    self.m.decl(29, &[element])
                } else {
                    let len = self.m.constant(U32, t.array as u32);
                    self.m.decl(28, &[element, len])
                };
                self.ptr_ty(UNIFORM_CONSTANT, array)
            };
            let variable = self.m.global(pointer, UNIFORM_CONSTANT);
            self.m.name(variable, &t.name);
            self.m.decorate(variable, 34, &[p.set as u32]);
            self.m.decorate(variable, 33, &[t.binding as u32]);
            if p.coherent != 0 {
                self.m.decorate(variable, 23, &[]);
            }
            let declaration = Declaration {
                image,
                sampled,
                element_ptr,
                variable,
                indexed: p.array != 0,
                ty: t.declared_type,
                component: p.component,
                bias: t.bias,
                row_width: t.row_width,
            };
            let key = (storage, t.set, t.binding);
            ensure!(
                self.images.declarations.insert(key, declaration).is_none(),
                "Duplicate image or sampler declaration at set {}, binding {}",
                t.set,
                t.binding
            );
        }
        Ok(())
    }

    fn image_capabilities(&mut self, p: &resource::Plan) {
        let storage = p.selection == resource::STORAGE_IMAGE;
        if p.dimension == 0 {
            self.m.cap(if storage { 44 } else { 43 }); // Image1D, Sampled1D
        }
        if p.dimension == 3 && p.arrayed != 0 {
            self.m.cap(if storage { 34 } else { 45 }); // CubeArray
        }
        if p.multisample != 0 && storage {
            self.m.cap(27);
        }
        if p.multisample != 0 && p.arrayed != 0 {
            self.m.cap(48);
        }
        if p.extended_formats != 0 || matches!(p.format, 6..=20 | 25..=29 | 34..=39) {
            self.m.cap(49); // StorageImageExtendedFormats
        }
    }

    pub(super) fn texture(&mut self, inst: &Inst) -> Result<()> {
        let tex = inst.tex.as_ref().context("Missing texture descriptor")?;
        let image = matches!(
            inst.base(),
            op::IMAGE_LOAD | op::IMAGE_STORE | op::IMAGE_ATOMIC
        );
        let decl = self.images.get(image, tex.set, tex.binding)?;
        let mut operands = inst.src.as_slice();
        if image {
            return self.storage_image(inst, tex, decl, decl.variable, operands);
        }
        let query = matches!(
            inst.base(),
            op::TEXTURE_QUERY_SAMPLES | op::TEXTURE_QUERY_SIZE
        );
        let loaded = self.load_sampled_image(tex, decl, query, &mut operands)?;
        match inst.base() {
            op::LOD => self.storage_image(inst, tex, decl, loaded, operands),
            op::TEXTURE_SAMPLE => self.texture_sample(inst, tex, decl, loaded, operands),
            op::TEXTURE_QUERY_SAMPLES | op::TEXTURE_QUERY_SIZE => {
                self.texture_query(inst, decl, loaded, operands)
            }
            _ => bail!("Invalid texture operation {}", inst.op),
        }
    }

    fn texture_source(&mut self, src: &mut &[V], ty: i32) -> Result<u32> {
        let (&v, rest) = src.split_first().context("Missing texture source")?;
        *src = rest;
        self.get(v, ty)
    }

    fn load_descriptor(&mut self, d: Declaration, ty: u32, src: &mut &[V]) -> Result<u32> {
        let ptr = if d.indexed {
            let index = self.texture_source(src, S32)?;
            self.m.result(65, d.element_ptr, &[d.variable, index])
        } else {
            d.variable
        };
        Ok(self.m.result(61, ty, &[ptr]))
    }

    fn load_sampled_image(
        &mut self,
        tex: &Texture,
        d: Declaration,
        query: bool,
        src: &mut &[V],
    ) -> Result<u32> {
        if tex.sampler_binding < 0 {
            let sampled = self.load_descriptor(d, d.sampled, src)?;
            return Ok(if query {
                self.m.result(100, d.image, &[sampled]) // OpImage
            } else {
                sampled
            });
        }
        let image = self.load_descriptor(d, d.image, src)?;
        let sampler = self
            .images
            .get(false, tex.sampler_set, tex.sampler_binding)?;
        if query {
            if sampler.indexed {
                *src = src.get(1..).context("Missing sampler array index")?;
            }
            Ok(image)
        } else {
            let state = self.load_descriptor(sampler, sampler.image, src)?;
            Ok(self.m.result(86, d.sampled, &[image, state])) // OpSampledImage
        }
    }

    // Metal's buffer view may start at the preceding aligned address.
    // Bank 26 holds the element offset, followed by the logical row width
    // for wrapped 1D fetches. Descriptor arrays have an entry per element.
    fn image_table_word(&mut self, inst: &Inst, d: Declaration, index: i32) -> Result<u32> {
        let (row, column) = if d.indexed {
            let v = *inst
                .src
                .first()
                .context("Missing indexed buffer texture source")?;
            let id = self.get(v, U32)?;
            let base = self.m.constant(U32, index as u32);
            let slot = self.op(128, U32, &[id, base]);
            let two = self.m.constant(U32, 2);
            let three = self.m.constant(U32, 3);
            (
                self.op(194, U32, &[slot, two]),
                self.op(199, U32, &[slot, three]),
            )
        } else {
            (
                self.m.constant(S32, (index >> 2) as u32),
                self.m.constant(S32, (index & 3) as u32),
            )
        };
        self.bias(row, column)
    }

    fn biased_coord(&mut self, inst: &Inst, d: Declaration, coord: u32) -> Result<u32> {
        if d.bias < 0 {
            return Ok(coord);
        }
        let bias = self.image_table_word(inst, d, d.bias)?;
        let original = self.cast(S32, U32, coord);
        let shifted = self.op(128, U32, &[original, bias]);
        // A negative coordinate must not become a valid read of the gap
        // between the aligned base and the beginning of the actual image.
        let before = self.op(176, BOOL, &[shifted, bias]);
        let selected = self.op(169, U32, &[before, original, shifted]);
        Ok(self.cast(U32, S32, selected))
    }

    fn wrap_coord(&mut self, inst: &Inst, d: Declaration, coord: u32) -> Result<u32> {
        let x = self.op(81, S32, &[coord, 0]);
        let shifted = self.biased_coord(inst, d, x)?;
        let mut moved = self.cast(S32, U32, shifted);
        if d.row_width >= 0 {
            let linear = self.cast(S32, U32, x);
            let width = self.image_table_word(inst, d, d.row_width)?;
            let zero = self.m.constant(U32, 0);
            let ordinary = self.op(170, BOOL, &[width, zero]);
            let inside = self.op(176, BOOL, &[linear, width]);
            let valid = self.op(166, BOOL, &[ordinary, inside]);
            let past_end = self.m.constant(U32, u32::MAX);
            moved = self.op(169, U32, &[valid, moved, past_end]);
        }
        let mask = self.m.constant(U32, 0x3fff);
        let bits = self.m.constant(U32, 14);
        let x = self.op(199, U32, &[moved, mask]);
        let y = self.op(194, U32, &[moved, bits]);
        let x = self.cast(U32, S32, x);
        let y = self.cast(U32, S32, y);
        Ok(self.op(80, S32 | V2, &[x, y]))
    }

    fn texture_query(
        &mut self,
        inst: &Inst,
        d: Declaration,
        image: u32,
        mut src: &[V],
    ) -> Result<()> {
        let samples = inst.base() == op::TEXTURE_QUERY_SAMPLES;
        let ms = d.ty & (1 << 9) != 0;
        let buffer = d.ty & 255 == 2;
        // OpImageQuerySamples requires a multisample image. Buffer
        // textures and multisample images have only one mip level.
        if (samples && !ms) || (!samples && inst.index == 3 && (buffer || ms)) {
            let one = self.m.constant(S32, 1);
            return self.store_result(inst, S32, one);
        }
        let plan = sample::feo_ryu_spv_query(d.ty as u32, inst.index, i32::from(samples));
        ensure!(plan != 0, "Invalid sampler type {}", d.ty);
        let dim = plan & 255;
        let ty = S32 | (((dim - 1) as i32) << 8);
        let mut size = if plan & 256 != 0 {
            let lod = self.texture_source(&mut src, S32)?;
            self.op(plan >> 16, ty, &[image, lod])
        } else {
            self.op(plan >> 16, ty, &[image])
        };
        if plan & 512 != 0 && d.bias >= 0 {
            let bias = self.image_table_word(inst, d, d.bias)?;
            let bias = self.cast(U32, S32, bias);
            size = self.op(130, S32, &[size, bias]);
        }
        ensure!(
            (0..=3).contains(&inst.index),
            "Invalid texture query component {}",
            inst.index
        );
        if inst.base() == op::TEXTURE_QUERY_SIZE && inst.index < 3 && inst.index as u32 >= dim {
            // NVN reports unit extent for an absent axis, matching
            // feo_pool_query. A provisional 2D declaration may be retried
            // with the actual descriptor shape after the first translation.
            size = self.m.constant(S32, 1);
        } else if dim > 1 {
            size = self.op(81, S32, &[size, inst.index as u32]);
        }
        if plan & 1024 != 0 && d.row_width >= 0 {
            let width = self.image_table_word(inst, d, d.row_width)?;
            let zero = self.m.constant(U32, 0);
            let limit = self.m.constant(U32, 16384);
            let wrapped = self.op(171, BOOL, &[width, zero]);
            let small = self.op(176, BOOL, &[width, limit]);
            let clamped = self.op(169, U32, &[small, width, limit]);
            let clamped = self.cast(U32, S32, clamped);
            size = self.op(169, S32, &[wrapped, clamped, size]);
        }
        self.store_result(inst, S32, size)
    }

    fn store_channels(&mut self, inst: &Inst, scalar: i32, vector: u32) -> Result<()> {
        let mask = inst.index as u32;
        ensure!(
            mask & !15 == 0 && inst.dst.len() <= mask.count_ones() as usize,
            "Invalid image component mask {mask:#x} for {} destinations",
            inst.dst.len()
        );
        let mut mask = mask;
        // The IR assigns destinations in ascending channel order. Extracting
        // directly avoids an intermediate vector shuffle before scalar writes.
        for &dst in &inst.dst {
            let component = self.op(81, scalar, &[vector, mask.trailing_zeros()]);
            self.put(dst, scalar, component)?;
            mask &= mask - 1;
        }
        Ok(())
    }

    fn storage_image(
        &mut self,
        inst: &Inst,
        tex: &Texture,
        d: Declaration,
        image: u32,
        src: &[V],
    ) -> Result<()> {
        let lod = inst.base() == op::LOD;
        let scalar = if lod { F32 } else { d.component };
        let request = img::Image {
            operation: inst.base() as u32,
            sampler: tex.ty as u32,
            format: tex.format as u32,
            flags: tex.flags as u32,
            scalar: scalar as u8,
            sources: src.len() as u32,
            indexed: !lod && d.indexed,
            metal: true,
        };
        let mut steps = [img::Step::default(); 48];
        let n = img::plan(request, &mut steps).map_err(|error| match error {
            -1 => anyhow!("Metal image atomics require IGN without a predicate result; TRAP semantics are not implemented."),
            -2 => anyhow!("Metal 64-bit image atomics support a max or min with no result on 2D/2D-array/3D images only."),
            -3 => anyhow!("Metal image atomics support 32-bit buffer/2D/2D-array/3D images only."),
            -4 => anyhow!("Invalid sampler type {}", tex.ty),
            _ => anyhow!("Invalid SPIR-V image operation {}", inst.op),
        })?;
        let mut values = [0; img::RESULT as usize + 1];
        values[img::IMAGE as usize] = image;
        values[img::IMAGE_TYPE as usize] = d.image;
        values[img::IMAGE_PTR_TYPE as usize] = d.element_ptr;
        for step in &steps[..n] {
            let ty = values[step.ty as usize];
            let [a, b, c, d_id] = step.args.map(|slot| values[slot as usize]);
            let immediate = step.args[0] as u32;
            let id = match step.op {
                img::TYPE => self.m.ty(step.ty as i32),
                img::IMAGE_POINTER => self.ptr_ty(IMAGE_STORAGE, ty),
                img::SOURCE => {
                    let value = *src
                        .get(immediate as usize)
                        .context("Missing image source")?;
                    self.get(value, step.ty as i32)?
                }
                // The offline accessor does not advertise non-uniform
                // descriptor indexing to the planner.
                img::NON_UNIFORM => continue,
                img::VECTOR => self.m.decl(23, &[ty, immediate]),
                img::BIAS => self.biased_coord(inst, d, a)?,
                img::READ => {
                    if tex.format == 0 {
                        self.m.cap(55);
                    }
                    self.m.result(98, ty, &[a, b, 0])
                }
                img::SWIZZLE => return self.store_channels(inst, scalar, a),
                img::WRITE => {
                    if tex.format == 0 {
                        self.m.cap(56);
                    }
                    self.m.emit(99, &[a, b, c, 0]);
                    continue;
                }
                img::PAD => self.m.constant(scalar, 0),
                img::LABEL => self.m.id(),
                img::MERGE => {
                    self.m.emit(247, &[a, 0]);
                    continue;
                }
                img::CONDITIONAL => {
                    self.m.emit(250, &[a, b, c]);
                    continue;
                }
                img::ADD_LABEL => {
                    self.m.emit(248, &[a]);
                    continue;
                }
                img::BRANCH => {
                    self.m.emit(249, &[a]);
                    continue;
                }
                img::CONSTANT => self.m.literal(ty, immediate),
                img::COMPARE_EXCHANGE => {
                    self.m
                        .result(230, ty, &[a, b, c, c, d_id, values[img::VALUE as usize]])
                }
                img::EXTRACT_LOD => {
                    ensure!(
                        matches!(inst.index, 0 | 1),
                        "Invalid LOD component {}",
                        inst.index
                    );
                    self.m.result(81, ty, &[a, inst.index as u32])
                }
                code => {
                    let args = [a, b, c, d_id];
                    let len = step.args.iter().take_while(|&&slot| slot != 0).count();
                    self.m.result(code as u32, ty, &args[..len])
                }
            };
            values[step.dst as usize] = id;
        }
        if inst.base() == op::IMAGE_STORE || inst.dst.is_empty() {
            Ok(())
        } else {
            self.store_result(inst, scalar, values[img::RESULT as usize])
        }
    }

    // Sanitize the spatial components as a single vector. Array layers
    // are converted from integers and cannot carry a NaN. Keep the simple
    // unshared fragment case inline for the Metal border emulation pass.
    fn sample_coords(&mut self, p: sample::SamplePlan, src: &mut &[V]) -> Result<u32> {
        let dim = p.dimensions as usize;
        let width = p.width as usize;
        let scalar = p.scalar as i32;
        ensure!(src.len() >= width, "Incomplete texture coordinates");
        let clean = scalar == F32 && src[..dim].iter().any(|&v| !self.images.is_non_nan(v));
        let mut lanes = [0; 4];
        for lane in &mut lanes[..dim] {
            *lane = self.texture_source(src, scalar)?;
        }
        if dim != width {
            lanes[dim] = self.texture_source(src, S32)?;
        }
        self.images.begin_block(self.m.label_id());
        let key = (p.cache_tag, lanes);
        let cache = clean && p.cache_tag != 0;
        if cache && let Some(&id) = self.images.sanitized.get(&key) {
            return Ok(id);
        }
        if dim != width && scalar == F32 {
            lanes[dim] = self.op(111, F32, &[lanes[dim]]);
        }
        let count = if clean { dim } else { width };
        let shape = (count as i32 - 1) << 8;
        let mut value = if count == 1 {
            lanes[0]
        } else {
            self.op(80, scalar | shape, &lanes[..count])
        };
        if clean {
            let zero = self.m.constant(F32 | shape, 0);
            let mask = self.op(156, BOOL | shape, &[value]);
            value = self.op(169, F32 | shape, &[mask, zero, value]);
            if dim != width {
                for (i, component) in lanes[..dim].iter_mut().enumerate() {
                    *component = if dim == 1 {
                        value
                    } else {
                        self.op(81, F32, &[value, i as u32])
                    };
                }
                value = self.op(80, F32 | (((width - 1) as i32) << 8), &lanes[..width]);
            }
            if cache {
                self.images.sanitized.insert(key, value);
            }
        }
        Ok(value)
    }

    fn sample_vector(
        &mut self,
        src: &mut &[V],
        dim: usize,
        gradient: bool,
        constant: &mut bool,
    ) -> Result<u32> {
        let scalar = if gradient { F32 } else { S32 };
        let mut v = [0; 3];
        let mut literal = !gradient;
        for element in &mut v[..dim] {
            *element = self.texture_source(src, scalar)?;
            literal &= self.m.is_constant(*element);
        }
        if !gradient {
            *constant &= literal;
        }
        if dim == 1 {
            return Ok(v[0]);
        }
        let ty = self.m.ty(scalar | (((dim - 1) as i32) << 8));
        Ok(if literal {
            self.m.composite(ty, &v[..dim])
        } else {
            self.m.result(80, ty, &v[..dim])
        })
    }

    fn texture_sample(
        &mut self,
        inst: &Inst,
        tex: &Texture,
        d: Declaration,
        mut image: u32,
        mut src: &[V],
    ) -> Result<()> {
        let p = sample::sample(
            tex.ty as u32,
            tex.flags as u32,
            self.ctx.defs.stage == FRAGMENT,
        )
        .with_context(|| format!("Invalid texture sample type {}", tex.ty))?;
        let mut coordinates = self.sample_coords(p, &mut src)?;
        if p.actions & sample::BIAS_BUFFER != 0 {
            coordinates = self.biased_coord(inst, d, coordinates)?;
        }
        if p.actions & sample::WRAP != 0 {
            coordinates = self.wrap_coord(inst, d, coordinates)?;
        }

        // Source order can differ from SPIR-V operand order. Consume each
        // IR source exactly once, then choose constant vs dynamic encoding.
        let mut slots = [0; 14];
        let mut constant = true;
        let mut reads = p.sources;
        while reads != 0 {
            let slot = (reads & 15) as u8;
            reads >>= 4;
            slots[slot as usize] = match slot {
                sample::DREF | sample::BIAS => self.texture_source(&mut src, F32)?,
                sample::SAMPLE | sample::COMPONENT => self.texture_source(&mut src, S32)?,
                sample::LEVEL => self.texture_source(&mut src, p.scalar as i32)?,
                sample::ZERO => self.m.constant(F32, 0),
                _ => self.sample_vector(
                    &mut src,
                    p.dimensions as usize,
                    matches!(slot, sample::DX | sample::DY),
                    &mut constant,
                )?,
            };
        }
        if p.scalar as i32 == S32 {
            image = self.m.result(100, d.image, &[image]); // OpImage for OpImageFetch
        }
        let (mask, mut order) = if constant {
            (p.constant_mask, p.constant_order)
        } else {
            (p.dynamic_mask, p.dynamic_order)
        };
        let mut args = [0; 14];
        args[0] = image;
        args[1] = coordinates;
        let mut n = 2;
        if p.extra != 0 {
            args[n] = slots[p.extra as usize];
            n += 1;
        }
        args[n] = mask as u32;
        n += 1;
        while order != 0 {
            let slot = (order & 15) as u8;
            order >>= 4;
            args[n] = if slot == sample::QUAD {
                let vec2 = self.m.ty(S32 | V2);
                let four = self.m.constant(U32, 4);
                let array = self.m.decl(28, &[vec2, four]);
                self.m.composite(
                    array,
                    &slots[sample::OFFSET_0 as usize..sample::BIAS as usize],
                )
            } else {
                slots[slot as usize]
            };
            n += 1;
        }
        // The pinned selector chooses the implicit shadow instruction
        // when only gradients are present. SPIR-V requires ExplicitLod
        // for Grad, even when no scalar level was supplied.
        let opcode = if p.opcode == 89 && mask & 4 != 0 {
            90
        } else {
            p.opcode as u32
        };
        let vector = p.actions & sample::VECTOR != 0;
        let result_ty = if vector { F32 | V4 } else { F32 };
        let result = if !constant && p.actions & sample::SPLIT_GATHER != 0 {
            ensure!(
                p.actions & sample::CONFLICTING_OFFSETS == 0,
                "Conflicting single and four-offset texture gather"
            );
            // A varying four-offset gather cannot use ConstOffsets. Each
            // individual Offset gather contributes its fourth component.
            let mut texels = [0; 4];
            for (i, texel) in texels.iter_mut().enumerate() {
                args[n] = slots[sample::OFFSET_0 as usize + i];
                let gathered = self.op(opcode, result_ty, &args[..=n]);
                *texel = self.op(81, F32, &[gathered, 3]);
            }
            self.op(80, result_ty, &texels)
        } else {
            self.op(opcode, result_ty, &args[..n])
        };
        if vector {
            self.store_channels(inst, F32, result)
        } else {
            // A shadow compare has one result even for a multi-channel
            // write mask. Metal splats that scalar to each selected lane.
            // Reusing its ID avoids a width-changing OpBitcast.
            for &dest in &inst.dst {
                self.put(dest, F32, result)?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources;
    const DISCARD: i32 = 1 << 22;

    fn run(mut ctx: Context, ops: Vec<Inst>) -> Result<Vec<u32>> {
        ctx.defs.local = [32, 1, 1];
        ctx.functions.push(Function {
            ops,
            ..Default::default()
        });
        resources::finalize(&mut ctx)?;
        emit(&ctx)
    }

    fn operands(words: &[u32], opcode: u32) -> Vec<&[u32]> {
        let mut rest = &words[5..];
        let mut found = Vec::new();
        while let Some(&header) = rest.first() {
            let n = (header >> 16) as usize;
            assert!((1..=rest.len()).contains(&n));
            if header & 65535 == opcode {
                found.push(&rest[1..n]);
            }
            rest = &rest[n..];
        }
        found
    }

    fn instruction(op: i32, tex: Texture, index: i32, src: Vec<V>) -> Inst {
        Inst {
            op,
            tex: Some(tex),
            index,
            src,
            dst: if op == op::IMAGE_STORE {
                Vec::new()
            } else {
                vec![V::Local(1)]
            },
            ..Default::default()
        }
    }

    #[test]
    fn metal_atomic_bounds_results_and_wide_markers() -> Result<()> {
        for i in 0..256 {
            let ty = [2, 3, 259, 4][(i % 4) as usize];
            let count = match ty {
                2 => 1,
                3 => 2,
                _ => 3,
            };
            let x = i - 64;
            for mode in [2, 9, 1] {
                let wide = mode == 1;
                if wide && ty == 2 {
                    continue;
                }
                let format = if wide { 23 } else { 11 };
                let flags = if wide {
                    ((1 + (i / 4) % 2) << 16) | DISCARD
                } else {
                    mode << 16
                };
                let mut ctx = Context::default();
                let binding =
                    ctx.resources
                        .texture(op::IMAGE_ATOMIC, ty, format, flags, -1, 72, 1, false);
                let tex = Texture {
                    ty,
                    format,
                    binding,
                    flags,
                    ..Default::default()
                };
                let mut src = vec![V::Const(x); count];
                src.push(V::Const(i + 17));
                if mode != 2 {
                    src.push(V::Const(i + 29));
                }
                let mut ops = vec![instruction(op::IMAGE_ATOMIC, tex, 0, src)];
                if !wide {
                    let mut args = vec![V::Const(0); count];
                    args.push(V::Local(1));
                    ops.push(instruction(
                        op::IMAGE_ATOMIC,
                        Texture {
                            flags: DISCARD,
                            ..tex
                        },
                        0,
                        args,
                    ));
                }
                let module = run(ctx, ops)?;
                let n = if wide { 1 } else { 2 };
                // Buffer views also guard negative indices before applying the Metal bias.
                assert_eq!(
                    operands(&module, 176).len(),
                    if ty == 2 { 2 * n } else { n }
                );
                for opcode in [60, 104, 247, 250] {
                    assert_eq!(operands(&module, opcode).len(), n, "{i} {mode} {opcode}");
                }
                let phis = operands(&module, 245);
                if wide {
                    assert!(phis.is_empty());
                    let markers = operands(&module, if (i / 4) % 2 == 0 { 237 } else { 239 });
                    assert_eq!(markers.len(), 2);
                    assert_eq!(markers[0][2], markers[1][2]);
                    assert_ne!(markers[0][5], markers[1][5]);
                } else {
                    assert_eq!(phis.len(), 1);
                    let first = operands(&module, if mode == 9 { 230 } else { 239 });
                    assert_eq!(first.len(), 1);
                    assert_eq!(first[0][1], phis[0][2]);
                    assert_eq!(operands(&module, 234).len(), 1);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn storage_formats_retain_component_types_and_mask_order() -> Result<()> {
        for format in 0..40 {
            for ty in [1, 2, 3, 4, 257, 259] {
                let mut ctx = Context::default();
                let array = if format % 2 == 0 { 1 } else { 4 };
                let binding =
                    ctx.resources
                        .texture(op::IMAGE_STORE, ty, format, 256, -1, 72, array, false);
                let tex = Texture {
                    ty,
                    format,
                    flags: 256,
                    binding,
                    ..Default::default()
                };
                let width = match ty {
                    1 | 2 => 1,
                    3 | 257 => 2,
                    _ => 3,
                };
                let mut coords = vec![V::Const(format); width];
                if array != 1 {
                    coords.insert(0, V::Const(0));
                }
                let mut load = instruction(op::IMAGE_LOAD, tex, 13, coords.clone());
                load.dst = vec![V::Local(1), V::Local(2), V::Local(3)];
                coords.extend_from_slice(&load.dst);
                let store = instruction(op::IMAGE_STORE, tex, 1, coords);
                let module = run(ctx, vec![load, store])?;
                let image = operands(&module, 25)[0];
                let [format, scalar] = crate::spirv_types::images()[format as usize];
                assert_eq!(image[7], format as u32);
                let component = operands(&module, if scalar == F32 { 22 } else { 21 });
                assert!(component.iter().any(
                    |t| t[0] == image[1] && (scalar == F32 || t[2] == u32::from(scalar == S32))
                ));
                let read = operands(&module, 98)[0][1];
                let lanes: Vec<_> = operands(&module, 81)
                    .iter()
                    .filter(|op| op[2] == read)
                    .map(|op| op[3])
                    .collect();
                assert_eq!(lanes, [0, 2, 3]);
                assert_eq!(operands(&module, 99).len(), 1);
            }
        }
        Ok(())
    }

    #[test]
    fn separate_combined_and_indexed_queries_keep_source_order() -> Result<()> {
        for i in 0..256 {
            let mut ctx = Context::default();
            let ty = [3, 259, 4, 5][(i % 4) as usize];
            let array = if i & 4 != 0 { 4 } else { 1 };
            let separate = i & 8 != 0;
            let lod = i & 16 != 0;
            let nan = i & 32 != 0;
            let levels = i & 64 != 0;
            let fragment = i & 128 != 0;
            if fragment {
                ctx.defs.stage = FRAGMENT;
            }
            let flags = if lod { 32 } else { 0 };
            let binding =
                ctx.resources
                    .texture(op::TEXTURE_SAMPLE, ty, 0, flags, 2, 8, array, separate);
            let mut tex = Texture {
                ty,
                binding,
                flags,
                ..Default::default()
            };
            let mut coords = Vec::new();
            if array != 1 {
                coords.push(V::Const(i % 4));
            }
            if separate {
                tex.sampler_set = 0;
                tex.sampler_binding =
                    ctx.resources
                        .texture(op::TEXTURE_SAMPLE, 0, 0, 0, 2, 10, 8, true);
                coords.push(V::Const(i % 8));
            }
            let mut query = coords.clone();
            if !levels {
                query.push(V::Const(i % 11));
            }
            coords.push(V::Const(if nan { 0x7fc0_0000 | i } else { i }));
            coords.push(V::Const(0));
            if ty != 3 {
                coords.push(V::Const(1));
            }
            if lod {
                coords.push(V::Const(0));
            }
            let module = run(
                ctx,
                vec![
                    instruction(op::TEXTURE_SAMPLE, tex, 1 << (i % 4), coords),
                    instruction(
                        op::TEXTURE_QUERY_SIZE,
                        tex,
                        if levels { 3 } else { 0 },
                        query,
                    ),
                ],
            )?;
            assert_eq!(operands(&module, 86).len(), usize::from(separate));
            assert_eq!(operands(&module, 156).len(), usize::from(nan));
            assert_eq!(operands(&module, 111).len(), usize::from(ty == 259));
            assert_eq!(operands(&module, if levels { 106 } else { 103 }).len(), 1);
            let implicit = fragment && !lod;
            let reads = operands(&module, if implicit { 87 } else { 88 });
            assert_eq!(reads.len(), 1);
            assert_eq!(reads[0][4], if implicit { 0 } else { 2 });
            assert_eq!(
                operands(&module, 65).len(),
                2 * usize::from(array != 1) + usize::from(separate)
            );
        }
        Ok(())
    }

    #[test]
    fn four_offsets_select_array_or_four_gathers() -> Result<()> {
        for i in 0..256 {
            let mut ctx = Context::default();
            ctx.defs.stage = FRAGMENT;
            let ty = if i & 2 == 0 { 3 } else { 3 | 1024 };
            let flags = 2 | 128;
            let binding = ctx
                .resources
                .texture(op::TEXTURE_SAMPLE, ty, 0, flags, 2, 8, 1, false);
            let tex = Texture {
                ty,
                binding,
                flags,
                ..Default::default()
            };
            let dynamic = i & 1 != 0;
            let mut src = vec![V::Const(i), V::Const(0)];
            if ty != 3 {
                src.push(V::Const(0));
            }
            for j in 0..8 {
                src.push(if dynamic && j == 0 {
                    V::Reg(i % 32, 1)
                } else {
                    V::Const((i + j) % 16 - 8)
                });
            }
            if ty == 3 {
                src.push(V::Const(i % 4));
            }
            let module = run(ctx, vec![instruction(op::TEXTURE_SAMPLE, tex, 1, src)])?;
            let gathers = operands(&module, if ty == 3 { 96 } else { 97 });
            assert_eq!(gathers.len(), if dynamic { 4 } else { 1 });
            for gather in gathers {
                assert_eq!(gather[5], if dynamic { 16 } else { 32 });
            }
        }
        Ok(())
    }

    #[test]
    fn absent_axes_do_not_extract_past_the_physical_image_dimensions() -> Result<()> {
        for i in 0..256 {
            let mut ctx = Context::default();
            let ty = [1, 2, 3, 5, 257, 515][(i % 6) as usize];
            let binding = ctx
                .resources
                .texture(op::TEXTURE_QUERY_SIZE, ty, 0, 0, 2, 8, 1, false);
            let tex = Texture {
                ty,
                binding,
                ..Default::default()
            };
            let component = if ty <= 2 && i & 4 == 0 { 1 } else { 2 };
            let query = instruction(op::TEXTURE_QUERY_SIZE, tex, component, vec![V::Const(i)]);
            let module = run(ctx, vec![query])?;
            assert!(operands(&module, 81).is_empty());
            let signed = operands(&module, 21)
                .into_iter()
                .find(|args| args[1..] == [32, 1])
                .expect("signed int type")[0];
            assert!(
                operands(&module, 43)
                    .iter()
                    .any(|args| args[0] == signed && args[2] == 1)
            );
        }
        Ok(())
    }

    #[test]
    fn single_sample_images_and_level_zero_views_use_implicit_unit_counts() -> Result<()> {
        for i in 0..256 {
            let mut ctx = Context::default();
            let ty = [2, 3, 259, 4, 5, 515, 771, 257][(i % 8) as usize];
            let binding =
                ctx.resources
                    .texture(op::TEXTURE_QUERY_SAMPLES, ty, 0, 0, 2, i, 1, false);
            let tex = Texture {
                ty,
                binding,
                ..Default::default()
            };
            let samples = instruction(op::TEXTURE_QUERY_SAMPLES, tex, 0, vec![V::Const(0)]);
            let levels = instruction(op::TEXTURE_QUERY_SIZE, tex, 3, vec![V::Const(0)]);
            let module = run(ctx, vec![samples, levels])?;
            let multisample = matches!(ty, 515 | 771);
            assert_eq!(operands(&module, 107).len(), usize::from(multisample));
            assert_eq!(
                operands(&module, 106).len(),
                usize::from(!multisample && ty != 2)
            );
        }
        Ok(())
    }

    #[test]
    fn shadow_gradients_require_an_explicit_lod_opcode() -> Result<()> {
        for i in 0..256 {
            let mut ctx = Context::default();
            let ty = 1024 | if i % 2 == 0 { 3 } else { 259 };
            let binding = ctx
                .resources
                .texture(op::TEXTURE_SAMPLE, ty, 0, 4, 2, i, 1, false);
            let tex = Texture {
                ty,
                flags: 4,
                binding,
                ..Default::default()
            };
            let coords = vec![V::Const(i); 7 + (i % 2) as usize];
            let sample = instruction(op::TEXTURE_SAMPLE, tex, 1, coords);
            let module = run(ctx, vec![sample])?;
            assert!(operands(&module, 89).is_empty());
            assert_eq!(operands(&module, 90)[0][5], 4);
        }
        Ok(())
    }

    #[test]
    fn shadow_compare_broadcasts_the_same_scalar_to_every_selected_channel() -> Result<()> {
        for i in 0..256 {
            let mut ctx = Context::default();
            let ty = 3 | 1024;
            let binding = ctx
                .resources
                .texture(op::TEXTURE_SAMPLE, ty, 0, 32, 2, i, 1, false);
            let tex = Texture {
                ty,
                flags: 32,
                binding,
                ..Default::default()
            };
            let mask = 1 + i % 15;
            let mut sample = instruction(op::TEXTURE_SAMPLE, tex, mask, vec![V::Const(i); 4]);
            sample.dst = (0..mask.count_ones() as i32).map(V::Local).collect();
            let module = run(ctx, vec![sample])?;
            assert_eq!(operands(&module, 90).len(), 1);
            assert!(operands(&module, 81).is_empty());
            // Debug mode may materialize scalar stores but never treats
            // the shadow result as a vector.
            let float = operands(&module, 22)[0][0];
            assert_eq!(operands(&module, 90)[0][0], float);
        }
        Ok(())
    }

    #[test]
    fn wrapped_fetch_uses_independent_bias_and_width_table_entries() -> Result<()> {
        for i in 0i32..256 {
            let mut ctx = Context::default();
            let flags = 8 | 32 | 512;
            let binding = ctx
                .resources
                .texture(op::TEXTURE_SAMPLE, 3, 0, flags, 2, 8, 1, false);
            let tex = Texture {
                ty: 3,
                flags,
                binding,
                ..Default::default()
            };
            let x = i.wrapping_sub(128).wrapping_mul(16384).wrapping_add(i % 7);
            let read = instruction(
                op::TEXTURE_SAMPLE,
                tex,
                1,
                vec![V::Const(x), V::Const(0), V::Const(0)],
            );
            let query = instruction(op::TEXTURE_QUERY_SIZE, tex, 0, vec![V::Const(0)]);
            let module = run(ctx, vec![read, query])?;
            let tables = operands(&module, 65);
            assert_eq!(tables.len(), 3);
            assert_ne!(tables[0][5], tables[1][5]);
            assert_eq!(tables[1][5], tables[2][5]);
            assert_eq!(operands(&module, 95).len(), 1);
            assert_eq!(operands(&module, 194).len(), 1);
            assert_eq!(operands(&module, 199).len(), 1);
            assert_eq!(operands(&module, 169).len(), 4);
        }
        Ok(())
    }

    #[test]
    fn geometry_topology_reads_use_the_reserved_float_buffer() -> Result<()> {
        let mut ctx = Context::default();
        ctx.resources.vertex_resources(4, 0, false);
        let tex = Texture {
            ty: 2,
            flags: 8,
            binding: 1,
            set: 2,
            ..Default::default()
        };
        let read = instruction(op::TEXTURE_SAMPLE, tex, 1, vec![V::Const(7)]);
        let module = run(ctx, vec![read])?;
        let float = operands(&module, 22)[0][0];
        let ty = operands(&module, 25)[0];
        assert_eq!(ty[1..], [float, 5, 0, 0, 0, 1, 0]);
        assert_eq!(operands(&module, 95).len(), 1);
        assert_eq!(operands(&module, 81)[0][3], 0);
        assert!(operands(&module, 65).is_empty());
        Ok(())
    }

    #[test]
    fn proof_and_coordinate_reuse_stop_at_block_boundaries() {
        let mut images = Images::default();
        for i in 0..256 {
            let local = V::Local(i);
            images.begin_block(i as u32 + 1);
            assert!(images.sanitized.is_empty() && images.non_nan.is_empty());
            let key = (2, [i as u32, 1, 0, 0]);
            images.sanitized.insert(key, i as u32 + 1);
            images.observe(&Inst::new(op::COPY, [local], [V::Const(i)]));
            assert!(images.is_non_nan(local));
            images.observe(&Inst::new(op::COPY, [local], [V::Const(0x7fc0_0000 | i)]));
            assert!(!images.is_non_nan(local));
            images.observe(&Inst::new(
                op::CONVERT_S32_TO_FP32,
                [local],
                [V::Reg(i % 32, 1)],
            ));
            assert!(images.is_non_nan(local));
        }
    }
}
