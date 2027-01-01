// SPDX-License-Identifier: MIT
//! Bulk resource declarations for Ryujinx's SPIR-V generator.
//! Derived from CodeGen/Spirv/Declarations.cs, SamplerType.cs and
//! TextureUsageFlags.cs. Copyright (c) Ryujinx Team and Contributors and
//! Copyright (c) 2026 seedds.
//!
//! Plan all descriptors in emission order. The backend indexes declarations
//! by the original set even when the API requires zero in DescriptorSet.

const FORMATS: [[i32; 2]; 40] = crate::spirv_types::images();
const VULKAN: i32 = 1;
const R32G32_UINT: i32 = 23;
const IMAGE_COHERENT: i32 = 1 << 3;

const CONSTANT: i32 = 0;
const STORAGE: i32 = 1;
pub(crate) const TEXTURE: i32 = 2;
pub(crate) const IMAGE: i32 = 3;

// Negative selections preserve the original failure point during emission.
// A malformed image following valid samplers must not abort the batch early.
const INVALID_SAMPLER: i32 = -1;
const INVALID_IMAGE: i32 = -2;
pub(crate) const INVALID_FORMAT: i32 = -3;
pub(crate) const SAMPLER: i32 = 1;
pub(crate) const COMBINED: i32 = 2;
const SEPARATE: i32 = 3;
pub(crate) const STORAGE_IMAGE: i32 = 4;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub(crate) struct Plan {
    pub(crate) set: i32,
    pub(crate) block: i32,
    pub(crate) coherent: i32,
    pub(crate) selection: i32,
    pub(crate) array: i32,
    pub(crate) extended_formats: i32,
    pub(crate) component: i32,
    pub(crate) dimension: i32,
    pub(crate) depth: i32,
    pub(crate) arrayed: i32,
    pub(crate) multisample: i32,
    pub(crate) sampled: i32,
    pub(crate) format: i32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct Descriptor {
    pub(crate) kind: i32,
    pub(crate) set: i32,
    // Storage buffers carry membership of CoherentStorageBuffers.
    // Textures and images carry the complete TextureUsageFlags instead.
    pub(crate) flags: i32,
    pub(crate) sampler: i32,
    pub(crate) format: i32,
    pub(crate) length: i32,
    pub(crate) separate: i32,
    pub(crate) plan: Plan,
}

fn texture_plan(row: &Descriptor, plan: &mut Plan, need_extended: &mut bool) {
    let image = row.kind == IMAGE;
    // Descriptor arrays and arrayed textures are independent. Even a plain
    // sampler can be declared as an array of descriptors.
    plan.array = match row.length {
        1 => 0,
        0 => 1, // runtime array
        _ => 2, // explicitly sized
    };
    if !image && row.sampler == 0 {
        plan.selection = SAMPLER;
        return;
    }
    plan.dimension = match row.sampler & 0xff {
        1 => 0,                 // 1D
        2 => 5,                 // buffer
        dim @ 3..=5 => dim - 2, // 2D, 3D, cube
        _ => {
            plan.selection = if image {
                INVALID_IMAGE
            } else {
                INVALID_SAMPLER
            };
            return;
        }
    };
    plan.depth = (row.sampler >> 10) & 1;
    plan.arrayed = (row.sampler >> 8) & 1;
    plan.multisample = (row.sampler >> 9) & 1;

    // The pinned TypeImage call places AccessQualifier.ReadWrite (2) in
    // the Sampled operand for storage images. It emits no optional operand.
    if image {
        plan.sampled = 2;
        plan.coherent = i32::from(row.flags & IMAGE_COHERENT != 0);
        if *need_extended && row.format == R32G32_UINT {
            // Metal's 64-bit image atomic uses rg32ui. Emit the capability
            // exactly once, on the first matching storage image.
            plan.extended_formats = 1;
            *need_extended = false;
        }
        if let Some(&[format, component]) = FORMATS.get(row.format as usize) {
            plan.selection = STORAGE_IMAGE;
            plan.component = component;
            plan.format = format;
        } else {
            // GetComponentType returns FP32 before GetImageFormat throws.
            plan.selection = INVALID_FORMAT;
            plan.component = FORMATS[0][1];
        }
    } else {
        plan.sampled = 1;
        plan.component = FORMATS[0][1]; // FP32, ImageFormat.Unknown
        plan.selection = if row.separate == 0 {
            COMBINED
        } else {
            SEPARATE
        };
    }
}

pub(crate) fn plan_resources(rows: &mut [Descriptor], api: i32, metal_atomics: bool) {
    let mut need_extended = metal_atomics;
    for row in rows {
        let mut plan = Plan {
            set: if api == VULKAN { row.set } else { 0 },
            ..Plan::default()
        };
        match row.kind {
            CONSTANT => plan.block = 2, // Decoration.Block
            STORAGE => {
                plan.block = 3; // Decoration.BufferBlock
                plan.coherent = i32::from(row.flags != 0);
            }
            _ => texture_plan(row, &mut plan, &mut need_extended),
        }
        row.plan = plan;
    }
}

/// Plan a shader's constant buffers, storage buffers, textures and images.
/// All ABI fields use signed 32-bit words. No pointers are retained.
///
/// # Safety
/// With matching sizes and a positive count, a non-null aligned pointer must
/// point to `count` initialized, exclusively writable descriptor records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_resources(
    rows: *mut Descriptor,
    count: i32,
    stride: i32,
    api: i32,
    metal_atomics: i32,
) -> i32 {
    if count < 0 || stride != size_of::<Descriptor>() as i32 || !rows.is_aligned() {
        return -1;
    }
    if count == 0 {
        return 0;
    }
    if rows.is_null() {
        return -1;
    }
    // SAFETY: The caller supplies the initialized span. The byte length of
    // an i32 count of rows always fits isize on the arm64 target.
    let rows = unsafe { std::slice::from_raw_parts_mut(rows, count as usize) };
    if rows
        .iter()
        .any(|r| !matches!(r.kind, CONSTANT | STORAGE | TEXTURE | IMAGE))
    {
        return -1;
    }
    plan_resources(rows, api, metal_atomics != 0);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rows: &mut [Descriptor], api: i32, metal: bool) {
        // SAFETY: The full slice is initialized and exclusively borrowed.
        let status = unsafe {
            feo_ryu_spv_resources(
                rows.as_mut_ptr(),
                rows.len() as i32,
                80,
                api,
                i32::from(metal),
            )
        };
        assert_eq!(status, 0);
    }

    #[test]
    fn matches_ordered_spirv_operands() {
        // Emit one descriptor per module with pinned Declarations.DeclareAll.
        // Recover each row from OpDecorate, OpTypeImage, scalar, array, sampler
        // and element pointer declarations and OpCapability. FNV-mix the
        // resulting 32-bit words in Plan order, including absent operands.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for i in 0..2048 {
            let image = i & 256 != 0;
            let ty = ((i >> 3) % 5 + 1) | ((i & 7) << 8);
            let mut row = Descriptor {
                kind: if image { IMAGE } else { TEXTURE },
                set: i - 3,
                sampler: if !image && i % 11 == 0 { 0 } else { ty },
                flags: (i >> 2) & 15,
                format: (i / 5) % 40,
                length: [0, 1, 3, -2, 255][(i % 5) as usize],
                separate: i32::from(i % 3 == 1),
                ..Descriptor::default()
            };
            run(std::slice::from_mut(&mut row), (i >> 4) & 1, i & 32 != 0);
            let p = row.plan;
            for word in [
                p.set,
                p.block,
                p.coherent,
                p.selection,
                p.array,
                p.extended_formats,
                p.component,
                p.dimension,
                p.depth,
                p.arrayed,
                p.multisample,
                p.sampled,
                p.format,
            ] {
                hash = (hash ^ u64::from(word as u32)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        assert_eq!(hash, 0xcdec_80e2_da85_6afa);
    }

    #[test]
    fn buffer_bindings_and_one_metal_capability_per_shader() {
        let image = Descriptor {
            kind: IMAGE,
            set: 9,
            sampler: 3,
            flags: IMAGE_COHERENT,
            format: R32G32_UINT,
            ..Descriptor::default()
        };
        let mut rows = [
            Descriptor {
                kind: CONSTANT,
                ..image
            },
            Descriptor {
                kind: STORAGE,
                flags: 0,
                ..image
            },
            Descriptor {
                kind: STORAGE,
                flags: 1,
                ..image
            },
            Descriptor {
                kind: TEXTURE,
                ..image
            },
            Descriptor {
                format: 22,
                ..image
            },
            image,
            image,
        ];
        for api in [VULKAN, 0, -1] {
            for metal in [true, false, true] {
                run(&mut rows, api, metal);
                assert!(
                    rows.iter()
                        .all(|r| r.set == 9 && r.plan.set == if api == VULKAN { 9 } else { 0 })
                );
                assert_eq!(rows.map(|d| d.plan.block), [2, 3, 3, 0, 0, 0, 0]);
                assert_eq!(rows.map(|d| d.plan.coherent), [0, 0, 1, 0, 1, 1, 1]);
                assert_eq!(
                    rows.map(|d| d.plan.extended_formats),
                    [0, 0, 0, 0, 0, i32::from(metal), 0]
                );
                assert_eq!((rows[5].plan.component, rows[5].plan.format), (6, 35));
            }
        }
    }

    #[test]
    fn ordered_error_selection() {
        for invalid in [6, 255, 256, -1, i32::MIN] {
            let image = Descriptor {
                kind: IMAGE,
                sampler: invalid,
                format: -1,
                ..Descriptor::default()
            };
            let mut rows = [
                Descriptor {
                    kind: TEXTURE,
                    sampler: 0,
                    ..image
                },
                Descriptor {
                    kind: TEXTURE,
                    ..image
                },
                image,
                Descriptor {
                    sampler: 1,
                    ..image
                },
                Descriptor {
                    sampler: 2,
                    format: 40,
                    ..image
                },
                Descriptor {
                    kind: TEXTURE,
                    sampler: 3,
                    separate: 1,
                    ..image
                },
            ];
            run(&mut rows, VULKAN, true);
            assert_eq!(
                rows.map(|r| r.plan.selection),
                [
                    SAMPLER,
                    INVALID_SAMPLER,
                    INVALID_IMAGE,
                    INVALID_FORMAT,
                    INVALID_FORMAT,
                    SEPARATE
                ]
            );
            assert_eq!(rows[3].plan.component, 3);
        }
    }

    #[test]
    fn rejects_invalid_abi_before_writing() {
        assert_eq!(size_of::<Descriptor>(), 80);
        assert_eq!(std::mem::offset_of!(Descriptor, plan), 28);
        let mut rows = [
            Descriptor {
                set: 42,
                ..Descriptor::default()
            },
            Descriptor {
                kind: 4,
                ..Descriptor::default()
            },
        ];
        let original = rows;
        let ptr = rows.as_mut_ptr();
        // SAFETY: Bad pointers and lengths are rejected before access. The
        // valid span is two initialized records owned by this test.
        unsafe {
            assert_eq!(feo_ryu_spv_resources(std::ptr::null_mut(), 0, 80, 1, 0), 0);
            assert_eq!(feo_ryu_spv_resources(std::ptr::null_mut(), 1, 80, 1, 0), -1);
            assert_eq!(feo_ryu_spv_resources(ptr, -1, 80, 1, 0), -1);
            assert_eq!(feo_ryu_spv_resources(ptr.byte_add(1), 1, 80, 1, 0), -1);
            for stride in [-1, 0, 28, 79, 81, 160] {
                assert_eq!(feo_ryu_spv_resources(ptr, 1, stride, 1, 0), -1);
            }
            assert_eq!(feo_ryu_spv_resources(ptr, 2, 80, 1, 0), -1);
        }
        assert_eq!(rows, original);
    }
}
