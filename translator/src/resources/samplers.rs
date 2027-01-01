// SPDX-License-Identifier: MIT
//! Sampler bindings and Metal texture coordinate metadata. Adapted from
//! Ryujinx.Graphics.Shader/Translation/ResourceManager.cs, SamplerType.cs
//! and nxnative's dmsh_xlate accessor.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

use super::{Resources, ledger, resource_plan, rules};
use crate::ir::{Function, V};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::sync::LazyLock;

const ARRAY_LAYER: i32 = 1 << 8;
const INT_COORDS: i32 = 1 << 3;
const COHERENT: i32 = 1 << 8;
const BUFFER: i32 = 2;

/// The first non-query use determines the descriptor type. Code generation
/// uses the declaration at the last access. The two can differ when a query
/// precedes a sample or the same handle has multiple views.
#[derive(Clone, Debug)]
pub(crate) struct Sampler {
    pub(crate) set: i32,
    pub(crate) binding: i32,
    pub(crate) name: String,
    pub(crate) slot: i32,
    pub(crate) handle: i32,
    pub(crate) ty: i32,
    pub(crate) format: i32,
    pub(crate) flags: i32,
    pub(crate) declared_type: i32,
    pub(crate) declared_flags: i32,
    pub(crate) array: i32,
    pub(crate) separate: bool,
    pub(crate) accurate: bool,
    pub(crate) bias: i32,
    pub(crate) row_width: i32,
    pub(crate) c2: bool,
    proof_seen: bool,
}

impl Sampler {
    fn from_row(name: String, row: ledger::Texture) -> Self {
        Self {
            set: row.set,
            binding: row.binding,
            name,
            slot: row.slot,
            handle: row.handle,
            ty: row.kind,
            format: row.format,
            flags: row.flags,
            declared_type: row.kind,
            declared_flags: row.flags,
            array: row.length,
            separate: row.separate != 0,
            accurate: row.accurate != 0,
            bias: -1,
            row_width: -1,
            c2: false,
            proof_seen: false,
        }
    }

    fn reflect(&self) -> Value {
        let mut row = json!({
            "binding": self.binding, "type": self.ty,
            "format": crate::cli::format_name(self.format),
            "cbuf_slot": self.slot, "handle": self.handle, "array": self.array,
            "separate": self.separate, "flags": self.flags,
        });
        if self.bias >= 0 {
            row["tbx"] = json!(self.bias);
            if self.ty & 255 == 3 {
                row["row_bias"] = Value::Bool(true);
            }
        }
        if self.array > 1 && self.c2 {
            row["c2_slots"] = Value::Bool(true);
        }
        row
    }
}

// Keep declaration order stable within each class. Geometry-only resources
// use set 2 and do not refer to any descriptor in the game profile.
pub(super) fn reflect(resources: &[Sampler]) -> Value {
    let guest = resources.iter().filter(|r| r.set == 0);
    guest
        .clone()
        .filter(|r| r.array <= 1)
        .chain(guest.filter(|r| r.array > 1))
        .map(Sampler::reflect)
        .collect()
}

// Reuse the same names as the binding planner. Retain a single string
// allocation and cache offsets once across the entire translation batch.
struct Names {
    pool: String,
    offsets: Vec<usize>,
}

impl Names {
    fn at(&self, index: usize) -> &str {
        &self.pool[self.offsets[index]..self.offsets[index + 1] - 1]
    }
}

static NAMES: LazyLock<Names> = LazyLock::new(|| {
    let pool = rules::names();
    let offsets = std::iter::once(0)
        .chain(pool.match_indices('\0').map(|(at, _)| at + 1))
        .collect();
    Names { pool, offsets }
});

fn name(prefix: &str, image: bool, ty: i32, row: ledger::Texture) -> String {
    const NAME_COUNT: usize = 6;
    const FORMATS: usize = rules::KINDS * 8 * NAME_COUNT;
    let kind = if image {
        "i"
    } else if ty == 0 {
        "s"
    } else {
        "t"
    };
    let suffix = if row.length != 1 && ty != 0 {
        let variant = ((ty >> 8) & 7) as usize;
        let base = (ty & 255) as usize;
        NAMES.at((variant * rules::KINDS + base) * NAME_COUNT)
    } else {
        ""
    };
    let mut name = if row.slot < 0 {
        format!("{prefix}_{kind}{suffix}_tcb_{:X}", row.handle)
    } else {
        format!("{prefix}_{kind}{suffix}_cb{}_{:X}", row.slot, row.handle)
    };
    if image {
        name.push('_');
        if (0..40).contains(&row.format) {
            name.push_str(NAMES.at(FORMATS + row.format as usize));
        }
    }
    name
}

impl Resources {
    pub(super) fn vertex_texture(&mut self, binding: i32, name: impl Into<String>) {
        self.textures.push(Sampler::from_row(
            name.into(),
            ledger::Texture {
                set: 2,
                binding,
                kind: BUFFER,
                length: 1,
                ..Default::default()
            },
        ));
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "matches the shared resource request produced by emitters and bindless lowering"
    )]
    pub(crate) fn texture(
        &mut self,
        op: i32,
        ty: i32,
        format: i32,
        flags: i32,
        slot: i32,
        handle: i32,
        array: i32,
        separate: bool,
    ) -> i32 {
        if ty != 0 && !(1..rules::KINDS).contains(&((ty & 255) as usize)) {
            self.error = Some("invalid texture type");
            return -1;
        }
        // Render scale is fixed at one on this host. Only integer
        // coordinates and coherence contribute to the rule variant.
        let variant =
            usize::from(flags & INT_COORDS != 0) | (usize::from(flags & COHERENT != 0) << 1);
        let rule = i32::from(rules::texture_rule((op & 0xffff) as usize, variant));
        let image = rule & 16 != 0;
        let mut row = ledger::Texture {
            kind: ty,
            format: if image { format } else { 0 },
            slot,
            handle,
            length: array,
            separate: i32::from(separate),
            ..Default::default()
        };
        let rows = if image {
            &mut self.image_rows
        } else {
            &mut self.texture_rows
        };
        let index = row.merge(rows, rule);
        if index < 0 {
            row.binding = self.allocate(array);
            let sampler = Sampler::from_row(name(self.prefix, image, ty, row), row);
            if image {
                self.image_rows.push(row);
                self.images.push(sampler);
            } else {
                self.texture_rows.push(row);
                self.textures.push(sampler);
            }
        } else {
            rows[index as usize] = row;
            let items = if image {
                &mut self.images
            } else {
                &mut self.textures
            };
            if let Some(prev) = items
                .iter_mut()
                .find(|r| r.set == 0 && r.binding == row.binding)
            {
                if (prev.declared_type == 0) != (ty == 0) {
                    prev.name = name(self.prefix, image, ty, row);
                }
                prev.ty = row.kind;
                prev.flags = row.flags;
                prev.accurate = row.accurate != 0;
                prev.declared_type = ty;
                prev.declared_flags = rule & 15;
            }
        }
        row.binding
    }

    pub(crate) fn texture_types(&self, slot: i32, offset: i32, image: bool) -> Vec<i32> {
        let rows = if image {
            &self.image_rows
        } else {
            &self.texture_rows
        };
        rows.iter()
            .filter(|r| r.handle_at(slot, offset))
            .map(|r| r.kind)
            .collect()
    }

    pub(crate) fn is_array(&self, binding: i32, image: bool) -> bool {
        let rows = if image {
            &self.image_rows
        } else {
            &self.texture_rows
        };
        rows.iter()
            .find(|r| r.binding == binding)
            .is_some_and(|r| r.length != 1)
    }

    pub(crate) fn note_dynamic(&mut self, binding: i32, c2: bool) {
        if let Some(s) = self
            .textures
            .iter_mut()
            .find(|r| r.set == 0 && r.binding == binding)
        {
            s.c2 = c2 && (!s.proof_seen || s.c2);
            s.proof_seen = true;
        }
    }

    pub(super) fn note_bias(&mut self, image: bool, set: i32, binding: i32, wrap: bool) {
        if !self.bounds || set != 0 {
            return;
        }
        let (items, rows) = if image {
            (&mut self.images, &mut self.image_rows)
        } else {
            (&mut self.textures, &mut self.texture_rows)
        };
        let Some(sampler) = items
            .iter_mut()
            .find(|s| s.set == set && s.binding == binding)
        else {
            return;
        };
        if sampler.bias >= 0 {
            return;
        }
        let index = ledger::bias(
            rows,
            set,
            binding,
            sampler.array,
            image,
            wrap,
            &mut self.bias_entries,
        );
        if index >= 0 {
            sampler.bias = index;
            if wrap && !image {
                sampler.row_width = index + sampler.array;
            }
            self.metadata_table(super::BUFFER_BIAS);
        }
    }

    /// A handle accessed as both plain and array gets one array declaration.
    /// Supply layer zero immediately after the coordinates to plain samples
    /// (never to query operations). All functions participate in the decision.
    pub(super) fn unify_arrays(&mut self, functions: &mut [Function]) -> Result<()> {
        if !functions
            .iter()
            .flat_map(|f| &f.ops)
            .any(|op| op.tex.as_ref().is_some_and(|t| t.ty & ARRAY_LAYER != 0))
        {
            return Ok(());
        }
        let mut rows = Vec::new();
        let mut uses = Vec::new();
        for inst in functions.iter_mut().flat_map(|f| &mut f.ops) {
            let Some(tex) = &inst.tex else { continue };
            let length = self
                .textures
                .iter()
                .find(|t| t.set == tex.set && t.binding == tex.binding)
                .map_or(0, |t| t.array);
            rows.push([tex.set, tex.binding, tex.ty, inst.op, tex.flags, length]);
            uses.push(inst);
        }
        resource_plan::unify(&mut rows);
        for (inst, [set, binding, _, _, _, layer]) in uses.into_iter().zip(rows) {
            if layer == 0 {
                continue;
            }
            if layer > 0 {
                ensure!(
                    layer as usize <= inst.src.len(),
                    "texture sample missing coordinates"
                );
                inst.src.insert(layer as usize, V::Const(0));
            }
            if let Some(tex) = &mut inst.tex {
                tex.ty |= ARRAY_LAYER;
            }
            if let Some(s) = self
                .textures
                .iter_mut()
                .find(|s| s.set == set && s.binding == binding)
            {
                s.declared_type |= ARRAY_LAYER;
                if s.ty != 0 {
                    s.ty |= ARRAY_LAYER;
                }
            }
            if let Some(row) = self
                .texture_rows
                .iter_mut()
                .find(|r| r.set == set && r.binding == binding && r.kind != 0)
            {
                row.kind |= ARRAY_LAYER;
            }
        }
        Ok(())
    }
}
