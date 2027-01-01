// SPDX-License-Identifier: MIT
//! Shader resources and reflection, adapted from Ryujinx.Graphics.Shader's
//! ResourceManager, ShaderProperties and nxnative's dmsh_xlate accessor.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.
//!
//! Guest banks and descriptor slots are not SPIR-V bindings. The offline
//! accessor assigns all game resources a common ascending sequence in set 0,
//! including a contiguous range for each descriptor array. Geometry and ray
//! tracing also reserve resources that must never enter game reflection.

use crate::{
    ir::{Context, V, op, storage},
    resource_bindings as rules, resource_manager as ledger, resource_plan,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

#[cfg(test)]
pub(crate) mod differential;
mod memory;
mod samplers;
#[cfg(test)]
mod tests;

pub(crate) use memory::{Memory, io_entries};
pub(crate) use samplers::Sampler;

// AggregateType, shared with the SPIR-V declarations.
const ARRAY: i32 = 1 << 10;
const VEC4: i32 = 3 << 8;
const FLOAT: i32 = 3;
const INT: i32 = 5;
const UINT: i32 = 6;
const UNIFORM_SIZES: i32 = 25;
const BUFFER_BIAS: i32 = 26;
const STORAGE_LENGTHS: i32 = 27;

const UNIFORM: usize = rules::KINDS + rules::HANDLE_TYPES + rules::INSTRUCTIONS * 8;
const VECTORS: usize = UNIFORM + rules::BANKS;
const COMPUTE: usize = VECTORS + rules::BANKS;
static RULES: LazyLock<[u8; rules::RULES]> = LazyLock::new(|| {
    let mut rules = [0; rules::RULES];
    rules::binding_rules(&mut rules);
    rules
});

#[derive(Clone, Copy, Debug)]
pub(crate) struct Field {
    pub(crate) name: &'static str,
    pub(crate) ty: i32,
    pub(crate) length: i32,
}

impl Field {
    const fn new(name: &'static str, ty: i32, length: i32) -> Self {
        Self { name, ty, length }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Buffer {
    pub(crate) set: i32,
    pub(crate) binding: i32,
    pub(crate) name: String,
    pub(crate) fields: Vec<Field>,
    /// The guest slot, or -1 for a translator-owned resource.
    pub(crate) slot: i32,
    /// Index into the matching bounds table, or -1 if unbounded.
    pub(crate) bounded: i32,
    pub(crate) sparse: bool,
    pub(crate) coherent: bool,
    pub(crate) fixed_words: i32,
    used: bool,
}

impl Buffer {
    fn new(set: i32, binding: i32, name: impl Into<String>, fields: impl Into<Vec<Field>>) -> Self {
        Self {
            set,
            binding,
            name: name.into(),
            fields: fields.into(),
            slot: -1,
            bounded: -1,
            sparse: false,
            coherent: false,
            fixed_words: 0,
            used: false,
        }
    }

    fn read_fixed(&mut self, word: i32) {
        self.used = true;
        if self.bounded >= 0 {
            self.fixed_words = self.fixed_words.max(word.wrapping_add(1));
        }
    }

    fn support() -> Self {
        Self::new(
            0,
            0,
            "support_buffer",
            [
                Field::new("alpha_test", UINT, 1),
                Field::new("is_bgra", ARRAY | UINT, 8),
                Field::new("viewport_inverse", VEC4 | FLOAT, 1),
                Field::new("viewport_size", VEC4 | FLOAT, 1),
                Field::new("frag_scale_count", INT, 1),
                Field::new("render_scale", ARRAY | FLOAT, 73),
                Field::new("tfe_offset", VEC4 | INT, 1),
                Field::new("tfe_vertex_count", INT, 1),
            ],
        )
    }

    fn storage(set: i32, binding: i32, name: impl Into<String>, ty: i32) -> Self {
        Self::new(set, binding, name, [Field::new("data", ARRAY | ty, 0)])
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Resources {
    stage: i32,
    prefix: &'static str,
    next_binding: i32,
    bounds: bool,
    // Defer invalid guest references until finalization, before generating
    // any output. In particular a malformed shader must not panic or alias
    // the support buffer via a failed binding allocation.
    error: Option<&'static str>,
    pub(crate) constants: Vec<Buffer>,
    cb_positions: [i32; rules::BANKS],
    pub(crate) storage_buffers: Vec<Buffer>,
    storage_state: ledger::Storage,
    storage_rows: [[i32; 6]; 32],
    pub(crate) textures: Vec<Sampler>,
    pub(crate) images: Vec<Sampler>,
    texture_rows: Vec<ledger::Texture>,
    image_rows: Vec<ledger::Texture>,
    bias_entries: i32,
    queries: BTreeMap<Option<i32>, i32>,
    pub(crate) locals: Vec<Memory>,
    pub(crate) shared: Vec<Memory>,
    memory_ids: [[i32; 6]; 10],
    pub(crate) physical_pointers: bool,
    pub(crate) pointer_sites: Vec<(i32, i32, i32)>,
    pub(crate) ray_query_binding: Option<i32>,
    pub(crate) acceleration_structures: BTreeMap<i32, (i32, String)>,
}

impl Default for Resources {
    fn default() -> Self {
        Self::new(0, false, false)
    }
}

impl Resources {
    pub(crate) fn new(stage: i32, rt: bool, geometry: bool) -> Self {
        let prefix = ["cp", "vp", "tcp", "tep", "gp", "fp"]
            .get(stage as usize)
            .copied()
            .unwrap_or("invalid");
        Self {
            stage,
            prefix,
            next_binding: if rt {
                5
            } else if geometry {
                40
            } else {
                1
            },
            bounds: !rt,
            error: None,
            constants: vec![Buffer::support()],
            cb_positions: [-1; rules::BANKS],
            storage_buffers: Vec::new(),
            storage_state: ledger::Storage::default(),
            storage_rows: [[0; 6]; 32],
            textures: Vec::new(),
            images: Vec::new(),
            texture_rows: Vec::new(),
            image_rows: Vec::new(),
            bias_entries: 0,
            queries: BTreeMap::new(),
            locals: Vec::new(),
            shared: Vec::new(),
            memory_ids: [[-1; 6]; 10],
            physical_pointers: false,
            pointer_sites: Vec::new(),
            ray_query_binding: None,
            acceleration_structures: BTreeMap::new(),
        }
    }

    fn allocate(&mut self, count: i32) -> i32 {
        let first = self.next_binding;
        if count > 0
            && let Some(next) = first.checked_add(count)
        {
            self.next_binding = next;
            first
        } else {
            self.error = Some("invalid descriptor array length");
            -1
        }
    }

    // Keep the buffer itself available for direct IR operands. The
    // slot-to-index lookup also avoids a binding search on every read.
    fn bind_constant(&mut self, slot: i32, table: bool) -> Option<&mut Buffer> {
        let Some(&index) = self.cb_positions.get(slot as usize) else {
            self.error = Some("constant buffer slot out of range");
            return None;
        };
        if index >= 0 && (!table || slot != BUFFER_BIAS) {
            return self.constants.get_mut(index as usize);
        }
        let length = if table {
            match RULES[VECTORS + slot as usize] {
                0 => (self.bias_entries + 3) / 4,
                n => i32::from(n),
            }
        } else {
            0x10000 / 16 // Standard game cbufs contain 64 KiB in float4s.
        };
        if index >= 0 {
            let buffer = &mut self.constants[index as usize];
            // The bias table grows as additional buffer views are found.
            buffer.fields[0] = Field::new("data", ARRAY | VEC4 | UINT, length);
            return Some(buffer);
        }
        let binding = self.allocate(1);
        let ty = if table { UINT } else { FLOAT };
        let mut buffer = Buffer::new(
            0,
            binding,
            format!("{}_c{slot}", self.prefix),
            [Field::new("data", ARRAY | VEC4 | ty, length)],
        );
        buffer.slot = slot;
        buffer.used = table;
        if self.bounds && !table {
            buffer.bounded = i32::from(RULES[UNIFORM + slot as usize]) - 1;
        }
        self.cb_positions[slot as usize] = self.constants.len() as i32;
        self.constants.push(buffer);
        self.constants.last_mut()
    }

    fn metadata_table(&mut self, slot: i32) {
        let _ = self.bind_constant(slot, true);
    }

    pub(crate) fn constant(&mut self, slot: i32) -> i32 {
        self.bind_constant(slot, false)
            .map_or(-1, |buffer| buffer.binding)
    }

    pub(crate) fn constant_binding(&self, slot: i32) -> Option<i32> {
        let &position = self.cb_positions.get(slot as usize)?;
        Some(self.constants.get(position as usize)?.binding)
    }

    pub(crate) fn constant_slot(&self, binding: i32) -> Option<i32> {
        self.constants
            .iter()
            .find(|b| b.binding == binding && b.slot >= 0)
            .map(|b| b.slot)
    }

    pub(crate) fn used_constant(&mut self, binding: i32) {
        if let Some(b) = self.constants.iter_mut().find(|b| b.binding == binding) {
            b.used = true;
        }
    }

    // Constant propagation can eliminate an early binding completely.
    // Only surviving reads count toward a fixed extent or bounds table.
    fn note_read(&mut self, binding: i32, word: Option<i32>) {
        let Some(buffer) = self.constants.iter_mut().find(|b| b.binding == binding) else {
            self.error = Some("unbound constant buffer read");
            return;
        };
        if let Some(word) = word {
            buffer.read_fixed(word);
        } else {
            buffer.used = true;
            if buffer.bounded >= 0 {
                self.metadata_table(UNIFORM_SIZES);
            }
        }
    }

    pub(crate) fn storage(&mut self, bank: i32, word: i32, write: bool) -> Option<i32> {
        let (slot, action) =
            self.storage_state
                .bind(&mut self.storage_rows, bank, word, write, self.bounds)?;
        let mut binding = self.storage_rows[slot][1];
        if binding < 0 {
            binding = self.allocate(1);
            self.storage_rows[slot][..2].copy_from_slice(&[0, binding]);
            let mut buffer = Buffer::storage(0, binding, format!("{}_s{slot}", self.prefix), UINT);
            buffer.slot = slot as i32;
            self.storage_buffers.push(buffer);
        }
        if action != 0 {
            // Descriptor identity uses the low bank byte, while the
            // storage bounds rule compares the original bank. A later
            // alias can therefore require bounds for an existing binding.
            let buffer = self
                .storage_buffers
                .iter_mut()
                .rev()
                .find(|b| b.binding == binding)?;
            buffer.bounded = slot as i32;
            buffer.sparse = action == 2;
            self.metadata_table(STORAGE_LENGTHS);
        }
        Some(binding)
    }

    pub(crate) fn coherent(&mut self, binding: i32) {
        if let Some(b) = self
            .storage_buffers
            .iter_mut()
            .find(|b| b.binding == binding)
        {
            b.coherent = true;
        }
    }

    pub(crate) fn storage_descriptor(&self, binding: i32) -> Option<(i32, i32)> {
        self.storage_rows[..self.storage_state.count as usize]
            .iter()
            .find(|r| r[1] == binding)
            .map(|r| ((r[3] >> 16) & 0xff, r[3] & 0xffff))
    }

    pub(crate) fn compute_uniform(&self, binding: i32) -> Option<i32> {
        let (bank, word) = self.storage_descriptor(binding)?;
        if self.stage != 0 || bank != 0 {
            return None;
        }
        let slot = RULES.get(COMPUTE + word as usize)?.checked_sub(1)?;
        Some(i32::from(slot))
    }

    pub(crate) fn texture_query(&mut self, slot: Option<i32>) -> i32 {
        if let Some(&binding) = self.queries.get(&slot) {
            return binding;
        }
        let binding = self.allocate(1);
        let name = slot.map_or_else(|| "nvn_texture_query".into(), |s| format!("nvn_texq_{s}"));
        self.storage_buffers
            .push(Buffer::storage(0, binding, name, UINT));
        self.queries.insert(slot, binding);
        binding
    }

    pub(crate) fn acceleration(&mut self, slot: i32) -> i32 {
        if !(0..32).contains(&slot) {
            return -1;
        }
        if let Some(&(binding, _)) = self.acceleration_structures.get(&slot) {
            return binding;
        }
        let binding = self.allocate(1);
        self.acceleration_structures
            .insert(slot, (binding, format!("{}_as_{slot}", self.prefix)));
        binding
    }

    pub(crate) fn reflect(&self, result: &mut Value) {
        // The descriptor order is slot order for constants and insertion
        // order for storage. Both differ from declaration order when the
        // job also allocated internal buffers or a metadata query.
        let mut constants = [[0; 6]; rules::BANKS];
        for (slot, row) in constants.iter_mut().enumerate() {
            let index = self.cb_positions[slot];
            if let Some(b) = self.constants.get(index as usize) {
                *row = [
                    b.set,
                    b.binding,
                    b.slot,
                    b.fixed_words,
                    i32::from(b.used),
                    0,
                ];
            }
        }
        let n = resource_plan::descriptors(&mut constants, false, 0, 0) as usize;
        result["cbufs"] = constants[..n]
            .iter()
            .map(|row| json!({"binding": row[1], "slot": row[2], "fixed": row[5]}))
            .collect();
        let mut storage = self.storage_rows;
        let state = &self.storage_state;
        let n = resource_plan::descriptors(
            &mut storage[..state.count as usize],
            true,
            state.written,
            state.bounded,
        ) as usize;
        result["sbufs"] = storage[..n].iter().map(|row| {
            json!({"binding": row[1], "slot": row[2], "cb_slot": row[3], "cb_offset": row[4], "flags": row[5]})
        }).collect();
        result["textures"] = samplers::reflect(&self.textures);
        result["images"] = samplers::reflect(&self.images);
    }
}

pub(crate) fn finalize(ctx: &mut Context) -> Result<()> {
    let resources = &mut ctx.resources;
    resources.unify_arrays(&mut ctx.functions)?;
    for inst in ctx.functions.iter().flat_map(|f| &f.ops) {
        if inst.storage == storage::CONSTANT_BUFFER
            && let Some(&V::Const(binding)) = inst.src.first()
        {
            if inst.base() == op::LOAD && inst.src.len() == 4 {
                let fixed = match (inst.src[2], inst.src[3]) {
                    (V::Const(v), V::Const(c)) => Some(v.wrapping_mul(4).wrapping_add(c)),
                    _ => None,
                };
                resources.note_read(binding, fixed);
            } else {
                resources.used_constant(binding);
            }
        }
        for &src in &inst.src {
            if let V::Cbuf(slot, word) = src
                && let Some(buffer) = resources.bind_constant(slot, false)
            {
                buffer.read_fixed(word);
            }
        }
        if let Some(tex) = &inst.tex {
            const ROW_WRAP: i32 = 1 << 9;
            let wrap = tex.flags & ROW_WRAP != 0;
            if tex.ty & 255 == 2 || wrap {
                let image = matches!(
                    inst.base(),
                    op::IMAGE_LOAD | op::IMAGE_STORE | op::IMAGE_ATOMIC
                );
                resources.note_bias(image, tex.set, tex.binding, wrap);
            }
        }
    }
    if let Some(error) = resources.error {
        bail!("{error}");
    }
    Ok(())
}
