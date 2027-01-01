// SPDX-License-Identifier: MIT
//! Memory groups, geometry reservations and ray tracing buffers. Adapted
//! from Ryujinx.Graphics.Shader/Translation/{ResourceManager,
//! ResourceReservations, TranslatorContext, RayTracingDriver}.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

use super::{ARRAY, Buffer, FLOAT, Field, Resources, UINT, VEC4, ledger, resource_plan, rules};
use crate::shader_context;

#[derive(Clone, Debug)]
pub(crate) struct Memory {
    pub(crate) name: &'static str,
    pub(crate) ty: i32,
    pub(crate) words: i32,
    pub(crate) zero: bool,
}

impl Resources {
    fn add_memory(&mut self, memory: Memory, shared: bool) -> i32 {
        let dst = if shared {
            &mut self.shared
        } else {
            &mut self.locals
        };
        let id = dst.len() as i32;
        dst.push(memory);
        id
    }

    fn group(&mut self, group: i32, value: i32, vertices: i32, stage: i32) -> [i32; 7] {
        let mut rows = [[0; 4]; 6];
        let mut ids = if group == 4 { [0; 7] } else { [-1; 7] };
        let count = rules::memories(&mut rows, group, value, vertices, stage);
        if count < 1 {
            self.error = Some("invalid memory group");
            return ids;
        }
        for (i, &[name, ty, words, flags]) in rows[..count as usize].iter().enumerate() {
            let memory = Memory {
                name: rules::MEMORY_NAMES[name as usize],
                ty,
                words,
                zero: flags & 2 != 0,
            };
            let index = if group == 4 { name as usize - 4 } else { i };
            ids[index] = self.add_memory(memory, flags & 1 != 0);
        }
        ids
    }

    // A raw memory cache has either five or six entries. Its first use
    // chooses the layout, and each later instruction must see the same IDs.
    fn memory_group(&mut self, group: i32, value: i32) -> [i32; 6] {
        let index = group as usize;
        if index >= self.memory_ids.len() || group == 4 {
            self.error = Some("invalid memory group");
            return [-1; 6];
        }
        if self.memory_ids[index][0] < 0 {
            let ids = self.group(group, value, 0, 0);
            self.memory_ids[index].copy_from_slice(&ids[..6]);
        }
        self.memory_ids[index]
    }

    pub(crate) fn memory(&mut self, group: i32, value: i32) -> i32 {
        self.memory_group(group, value)[0]
    }

    pub(crate) fn cache(&mut self, group: i32, with_index: bool) -> [i32; 6] {
        self.memory_group(group, i32::from(with_index))
    }

    pub(crate) fn alloc_vertex(&mut self, stage: i32, count: i32, words: i32) -> [i32; 7] {
        // The offline geometry pass has independent, fixed inputs. It
        // explicitly tracks open primitives for the compute implementation.
        self.group(4, words, count, stage | 256)
    }

    fn vertex_info(&mut self, binding: i32) {
        self.constants.push(Buffer::new(
            0,
            binding,
            "vb_info",
            [
                Field::new("vertex_counts", VEC4 | UINT, 1),
                Field::new("geometry_counts", VEC4 | UINT, 1),
                Field::new("vertex_strides", ARRAY | VEC4 | UINT, 32),
                Field::new("vertex_offsets", ARRAY | VEC4 | UINT, 32),
            ],
        ));
    }

    pub(crate) fn vertex_resources(&mut self, stage: i32, mask: i32, feedback: bool) {
        let mut layout = [0; 14];
        layout[0] = i32::from(feedback);
        layout[1] = i32::from(stage >= 0);
        if resource_plan::reservations(&mut layout).is_none() {
            self.error = Some("invalid geometry resource reservations");
            return;
        }
        let mut rows = [[0; 2]; 39];
        // SAFETY: 39 initialized pairs cover the maximum plan including
        // four feedback buffers and 32 vertex attribute textures.
        let count = unsafe {
            shader_context::feo_ryu_context_resources(
                stage,
                i32::from(feedback),
                mask as u32,
                rows.as_mut_ptr(),
            )
        };
        for &[kind, index] in &rows[..count as usize] {
            match kind {
                0 => self.storage_buffers.push(Buffer::storage(
                    1,
                    layout[10] + index,
                    format!("tfe_data{index}"),
                    UINT,
                )),
                1 => self.vertex_info(layout[4]),
                2 => {
                    self.storage_buffers
                        .push(Buffer::storage(1, layout[5], "vertex_output", FLOAT))
                }
                3 => self.vertex_texture(layout[8], "ib_data"),
                4 => self.vertex_texture(layout[11] + index, format!("vb_data{index}")),
                5 => self.vertex_texture(layout[9], "trb_data"),
                6 => self.storage_buffers.push(Buffer::storage(
                    1,
                    layout[6],
                    "geometry_vb_output",
                    FLOAT,
                )),
                7 => self.storage_buffers.push(Buffer::storage(
                    1,
                    layout[7],
                    "geometry_ib_output",
                    UINT,
                )),
                _ => self.error = Some("invalid geometry resource"),
            }
        }
    }

    pub(crate) fn reader(&mut self, stage: i32) {
        if stage == 1 {
            self.vertex_info(1);
        }
        self.storage_buffers
            .push(Buffer::storage(1, 0, "vb_input", FLOAT));
    }

    pub(crate) fn ray(&mut self, parameter_words: i32) -> [i32; 3] {
        self.ray_query_binding = Some(1);
        self.constants.push(Buffer::new(
            0,
            2,
            "rt_dispatch",
            [Field::new(
                "words",
                ARRAY | VEC4 | UINT,
                parameter_words / 4,
            )],
        ));
        for (binding, name) in [(3, "rt_errors"), (4, "rt_instance_sbt")] {
            self.storage_buffers.push(Buffer::new(
                0,
                binding,
                name,
                [Field::new("words", ARRAY | UINT, 0)],
            ));
        }
        [
            ("native_registers", 336),
            ("current_hit", 34),
            ("continuation_fault", 1),
        ]
        .map(|(name, words)| {
            self.add_memory(
                Memory {
                    name,
                    ty: ARRAY | UINT,
                    words,
                    zero: false,
                },
                false,
            )
        })
    }
}

/// Expand the two stage maps into a compact declaration list and a
/// constant-time reverse map. Fixed geometry input may include padding.
pub(crate) fn io_entries(
    maps: &[i32],
    input: i32,
    output: i32,
    rows: &mut [[i32; 5]],
    reverse: &mut [u8],
) -> Option<usize> {
    const MAP: usize = 144;
    if maps.len() != 2 * MAP
        || reverse.len() < 2 * MAP
        || input as usize > MAP
        || output as usize > MAP
        || rows.len() < (input + output) as usize
    {
        return None;
    }
    // SAFETY: the length checks establish room for both maps and every
    // possible entry. All output arrays are exclusively borrowed.
    let count = unsafe {
        ledger::feo_ryu_io_entries(
            maps.as_ptr(),
            maps.len() as i32,
            input,
            output,
            rows.as_mut_ptr(),
            reverse.as_mut_ptr(),
        )
    };
    usize::try_from(count).ok()
}
