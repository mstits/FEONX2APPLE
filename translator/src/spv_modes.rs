// SPDX-License-Identifier: MIT
//! Module requirements and entry point modes for the Ryujinx SPIR-V generator.
//! Derived from CodeGen/Spirv/SpirvGenerator.cs, copyright (c) Ryujinx Team
//! and Contributors and copyright (c) 2026 seedds. The installer pins both
//! the input enums and the Khronos SPIR-V assignments used here.

const COMPUTE: i32 = 0;
const VERTEX: i32 = 1;
const TESS_CONTROL: i32 = 2;
const TESS_EVALUATION: i32 = 3;
const GEOMETRY: i32 = 4;
const FRAGMENT: i32 = 5;
const VULKAN: i32 = 1;
const SWIZZLE_ADD: i32 = 1 << 10;
const FSI: i32 = 1 << 11;

// Plain 32-bit fields on both sides. The I/O flags correspond to exact
// (storage, variable, location=0, component=0) matches in StructuredProgramInfo.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Inputs {
    pub(crate) stage: i32,
    pub(crate) api: i32,
    pub(crate) helpers: i32,
    pub(crate) patch: i32,
    pub(crate) spacing: i32,
    pub(crate) input_topology: i32,
    pub(crate) output_topology: i32,
    pub(crate) threads: i32,
    pub(crate) max_vertices: i32,
    pub(crate) local_size: [i32; 3],
    pub(crate) sparse_buffers: i32,
    pub(crate) physical_pointers: i32,
    pub(crate) float64: i32,
    pub(crate) feedback: i32,
    pub(crate) last_vertex_stage: i32,
    pub(crate) interlock: i32,
    pub(crate) passthrough: i32,
    pub(crate) host_passthrough: i32,
    pub(crate) clockwise: i32,
    pub(crate) upper_left: i32,
    pub(crate) early_z: i32,
    pub(crate) input_layer: i32,
    pub(crate) primitive_id: i32,
    pub(crate) sample_id: i32,
    pub(crate) barycentric: i32,
    pub(crate) barycentric_no_persp: i32,
    pub(crate) output_layer: i32,
    pub(crate) viewport_index: i32,
    pub(crate) viewport_mask: i32,
    pub(crate) depth: i32,
}

// Indices into the managed extension string table, in declaration order.
#[repr(i32)]
enum Extension {
    PhysicalStorage,
    Barycentric,
    Interlock,
    Passthrough,
    ViewportIndexLayer,
    ViewportArray,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Mode {
    pub(crate) code: i32,
    pub(crate) count: i32,
    pub(crate) args: [i32; 3],
}

// Largest case is a fragment shader with physical pointers, FP64, feedback,
// all optional inputs, interlock and a viewport mask. Geometry can also use
// all five modes. Keep these buffers inline for one allocation-free call.
#[repr(C)]
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Plan {
    pub(crate) addressing: i32,
    pub(crate) subgroup_lane: i32,
    pub(crate) capability_count: i32,
    pub(crate) extension_count: i32,
    pub(crate) mode_count: i32,
    pub(crate) capabilities: [i32; 17],
    pub(crate) extensions: [i32; 4],
    pub(crate) modes: [Mode; 5],
}

impl Plan {
    fn cap(&mut self, capability: i32) {
        self.capabilities[self.capability_count as usize] = capability;
        self.capability_count += 1;
    }

    fn extension(&mut self, extension: Extension) {
        self.extensions[self.extension_count as usize] = extension as i32;
        self.extension_count += 1;
    }

    fn mode<const N: usize>(&mut self, code: i32, args: [i32; N]) {
        let mode = &mut self.modes[self.mode_count as usize];
        mode.code = code;
        mode.count = N as i32;
        mode.args[..N].copy_from_slice(&args);
        self.mode_count += 1;
    }

    pub(crate) fn requirements(&mut self, input: &Inputs) {
        // Module serializes capabilities and extensions in separate lists.
        // Preserve insertion order within each list.
        self.cap(1); // Shader
        if input.physical_pointers != 0 || input.sparse_buffers != 0 {
            self.cap(5347); // PhysicalStorageBufferAddresses
            self.cap(11); // Int64
            self.extension(Extension::PhysicalStorage);
            self.addressing = 5348; // PhysicalStorageBuffer64
        }
        // GroupNonUniformBallot, Shuffle, Vote, ImageBuffer, ImageGatherExtended,
        // ImageQuery and SampledBuffer.
        for capability in [64, 65, 62, 47, 25, 50, 46] {
            self.cap(capability);
        }
        if input.float64 != 0 {
            self.cap(10);
        }
        if input.feedback != 0 && input.last_vertex_stage != 0 {
            self.cap(53); // TransformFeedback
        }
        match input.stage {
            FRAGMENT => {
                if input.input_layer != 0 || input.primitive_id != 0 {
                    self.cap(2); // Geometry
                }
                if input.sample_id != 0 {
                    self.cap(35); // SampleRateShading
                }
                if input.barycentric != 0 || input.barycentric_no_persp != 0 {
                    self.extension(Extension::Barycentric);
                    self.cap(5284); // FragmentBarycentricKHR
                }
                if input.interlock != 0 {
                    self.cap(5378); // FragmentShaderPixelInterlockEXT
                    self.extension(Extension::Interlock);
                }
            }
            GEOMETRY => {
                self.cap(2);
                if input.passthrough != 0 && input.host_passthrough != 0 {
                    self.extension(Extension::Passthrough);
                    self.cap(5251); // GeometryShaderPassthroughNV
                }
            }
            TESS_CONTROL | TESS_EVALUATION => self.cap(3), // Tessellation
            VERTEX => self.cap(4427),                      // DrawParameters
            _ => {}
        }
        if !matches!(input.stage, FRAGMENT | GEOMETRY | COMPUTE)
            && (input.output_layer != 0 || input.viewport_index != 0)
        {
            self.extension(Extension::ViewportIndexLayer);
            self.cap(5254); // ShaderViewportIndexLayerEXT
        }
        if input.viewport_mask != 0 {
            self.extension(Extension::ViewportArray);
            self.cap(5255); // ShaderViewportMaskNV
        }
        self.subgroup_lane = i32::from(input.helpers & SWIZZLE_ADD != 0);
    }

    pub(crate) fn execution_modes(&mut self, input: &Inputs) {
        match input.stage {
            TESS_CONTROL => self.mode(26, [input.threads]), // OutputVertices
            TESS_EVALUATION => {
                // Unknown patch types and spacings omit only the affected mode.
                if let Some(&patch) = [25, 22, 24].get(input.patch as usize) {
                    self.mode(patch, []); // Isolines, Triangles, Quads
                }
                if let Some(&spacing) = [1, 2, 3].get(input.spacing as usize) {
                    self.mode(spacing, []); // Equal, FractionalEven, FractionalOdd
                }
                // Vulkan inverts the front face.
                let clockwise = (input.clockwise != 0) ^ (input.api == VULKAN);
                self.mode(if clockwise { 4 } else { 5 }, []);
            }
            GEOMETRY => {
                // Negative codes defer exceptions until after AddEntryPoint,
                // in the same order as the two original topology switches.
                if !(0..=4).contains(&input.input_topology) {
                    return self.mode(-1, []);
                }
                self.mode(19 + input.input_topology, []);
                self.mode(0, [input.threads]); // Invocations
                let output = match input.output_topology {
                    1 => 27, // OutputPoints
                    6 => 28, // OutputLineStrip
                    7 => 29, // OutputTriangleStrip
                    _ => return self.mode(-2, []),
                };
                self.mode(output, []);
                self.mode(26, [input.max_vertices]); // OutputVertices
            }
            FRAGMENT => {
                self.mode(if input.upper_left != 0 { 7 } else { 8 }, []);
                if input.depth != 0 {
                    self.mode(12, []); // DepthReplacing
                }
                if input.early_z != 0 {
                    self.mode(9, []); // EarlyFragmentTests
                }
                if input.helpers & FSI != 0 && input.interlock != 0 {
                    self.mode(5366, []); // PixelInterlockOrderedEXT
                }
            }
            COMPUTE => self.mode(17, input.local_size), // LocalSize
            _ => {}
        }
        if input.feedback != 0 && input.last_vertex_stage != 0 {
            self.mode(11, []); // Xfb
        }
    }
}

/// # Safety
/// For matching sizes the caller provides a readable Inputs and a writable
/// Plan for this call. Neither address is retained. All bit patterns are valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_modes(
    input: *const Inputs,
    input_size: i32,
    output: *mut Plan,
    output_size: i32,
) -> i32 {
    if input.is_null()
        || output.is_null()
        || input_size != size_of::<Inputs>() as i32
        || output_size != size_of::<Plan>() as i32
    {
        return -1;
    }
    // SAFETY: Sizes have been checked against the managed layout. Copy before
    // writing so no Rust references alias the caller's storage.
    let input = unsafe { input.read_unaligned() };
    let mut plan = Plan::default();
    plan.requirements(&input);
    plan.execution_modes(&input);
    // SAFETY: The caller supplied space for a complete Plan.
    unsafe { output.write_unaligned(plan) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: Inputs) -> Plan {
        let mut output = Plan::default();
        // Use the byte counts and ABI exercised by the managed adapter.
        assert_eq!(size_of::<Inputs>(), 128);
        assert_eq!(size_of::<Plan>(), 204);
        let status = unsafe { feo_ryu_spv_modes(&input, 128, &mut output, 204) };
        assert_eq!(status, 0);
        output
    }

    fn modes(plan: &Plan) -> Vec<(i32, &[i32])> {
        plan.modes[..plan.mode_count as usize]
            .iter()
            .map(|m| (m.code, &m.args[..m.count as usize]))
            .collect()
    }

    #[test]
    fn fragment_inputs_and_mode_gates() {
        // Exercise every combination of the optional fragment inputs, including
        // aliases, and the separate host and shader interlock gates.
        for mask in 0..8192 {
            let bit = |index: u32| (mask >> index) & 1;
            let p = run(Inputs {
                stage: FRAGMENT,
                physical_pointers: bit(0),
                sparse_buffers: bit(1) * 3,
                input_layer: bit(2),
                primitive_id: bit(3),
                sample_id: bit(4),
                barycentric: bit(5),
                barycentric_no_persp: bit(6),
                interlock: bit(7),
                helpers: bit(8) * 2048 + bit(9) * 1024,
                upper_left: bit(10),
                early_z: bit(11),
                depth: bit(12),
                float64: 1,
                feedback: 1,
                last_vertex_stage: 1,
                output_layer: 1,
                viewport_index: 1,
                viewport_mask: 1,
                ..Inputs::default()
            });
            let physical = mask & 3 != 0;
            assert_eq!(p.addressing, if physical { 5348 } else { 0 });
            assert_eq!(p.subgroup_lane, bit(9));
            let mut caps = vec![1];
            let mut exts = vec![];
            if physical {
                caps.extend([5347, 11]);
                exts.push(0);
            }
            caps.extend([64, 65, 62, 47, 25, 50, 46, 10, 53]);
            for (bits, cap) in [(12, 2), (16, 35), (96, 5284), (128, 5378)] {
                if mask & bits != 0 {
                    caps.push(cap);
                }
            }
            caps.push(5255);
            if mask & 96 != 0 {
                exts.push(1);
            }
            if mask & 128 != 0 {
                exts.push(2);
            }
            exts.push(5);
            assert_eq!(&p.capabilities[..p.capability_count as usize], caps);
            assert_eq!(&p.extensions[..p.extension_count as usize], exts);
            let mut expected: Vec<(i32, &[i32])> = vec![(8 - bit(10), &[])];
            for (bits, code) in [(4096, 12), (2048, 9), (384, 5366)] {
                if mask & bits == bits {
                    expected.push((code, &[]));
                }
            }
            expected.push((11, &[]));
            assert_eq!(modes(&p), expected);
        }
    }

    #[test]
    fn geometry_topology_and_error_order() {
        for input in [0, 1, 2, 3, 4, 5, 255] {
            for output in 0..=255 {
                let p = run(Inputs {
                    stage: GEOMETRY,
                    input_topology: input,
                    output_topology: output,
                    threads: i32::MIN,
                    max_vertices: i32::MAX,
                    passthrough: 1,
                    host_passthrough: 1,
                    last_vertex_stage: 1,
                    feedback: 1,
                    ..Inputs::default()
                });
                assert_eq!(&p.capabilities[8..11], &[53, 2, 5251]);
                assert_eq!(&p.extensions[..p.extension_count as usize], &[3]);
                let mut expected: Vec<(i32, &[i32])> = vec![];
                if input > 4 {
                    expected.push((-1, &[]));
                } else {
                    expected.push(([19, 20, 21, 22, 23][input as usize], &[]));
                    expected.push((0, &[i32::MIN]));
                    if let Some(index) = [1, 6, 7].iter().position(|&x| x == output) {
                        expected.push((27 + index as i32, &[]));
                        expected.push((26, &[i32::MAX]));
                        expected.push((11, &[]));
                    } else {
                        expected.push((-2, &[]));
                    }
                }
                assert_eq!(modes(&p), expected);
            }
        }
    }

    #[test]
    fn tessellation_winding_and_unknown_fields() {
        for (api, cw, winding) in [(0, 0, 5), (0, 1, 4), (1, 0, 4), (1, 1, 5), (2, 1, 4)] {
            for (patch, shape) in [(-1, 0), (0, 25), (1, 22), (2, 24), (3, 0)] {
                for (spacing, step) in [(-1, 0), (0, 1), (1, 2), (2, 3), (3, 0)] {
                    let p = run(Inputs {
                        stage: TESS_EVALUATION,
                        api,
                        clockwise: cw,
                        patch,
                        spacing,
                        output_layer: 1,
                        feedback: 1,
                        ..Inputs::default()
                    });
                    assert_eq!(&p.capabilities[8..10], &[3, 5254]);
                    assert_eq!(&p.extensions[..p.extension_count as usize], &[4]);
                    let expected: Vec<_> = [shape, step, winding]
                        .into_iter()
                        .filter(|&mode| mode != 0)
                        .map(|mode| (mode, &[][..]))
                        .collect();
                    assert_eq!(modes(&p), expected);
                }
            }
        }
    }

    #[test]
    fn compute_vertex_and_control() {
        let mut input = Inputs {
            local_size: [i32::MIN, 0, i32::MAX],
            threads: -1,
            viewport_index: 1,
            ..Inputs::default()
        };
        let compute = run(input);
        assert_eq!(compute.capability_count, 8);
        assert_eq!(compute.extension_count, 0);
        assert_eq!(modes(&compute), [(17, input.local_size.as_slice())]);
        input.stage = VERTEX;
        let vertex = run(input);
        assert_eq!(&vertex.capabilities[8..10], &[4427, 5254]);
        assert_eq!(vertex.mode_count, 0);
        input.stage = TESS_CONTROL;
        assert_eq!(modes(&run(input)), [(26, &[-1][..])]);
    }

    #[test]
    fn unaligned_compute_wire_image_has_no_overrun() {
        // Managed field positions, independent of the Rust struct initializer.
        let mut inputs = [0u8; 130];
        let mut output = [0xa5u8; 206];
        for (word, value) in [(2, 1024i32), (9, 2), (10, 4), (11, 8), (12, 1)] {
            inputs[1 + word * 4..5 + word * 4].copy_from_slice(&value.to_ne_bytes());
        }
        // SAFETY: Both byte buffers have an extra byte at either end, and
        // the ABI reads and writes without requiring 32-bit alignment.
        let status = unsafe {
            feo_ryu_spv_modes(
                inputs[1..].as_ptr().cast(),
                128,
                output[1..].as_mut_ptr().cast(),
                204,
            )
        };
        assert_eq!(status, 0);
        assert_eq!([output[0], output[205]], [0xa5; 2]);
        let mut expected = [0i32; 51];
        expected[..5].copy_from_slice(&[5348, 1, 10, 1, 1]);
        expected[5..15].copy_from_slice(&[1, 5347, 11, 64, 65, 62, 47, 25, 50, 46]);
        expected[26..31].copy_from_slice(&[17, 3, 2, 4, 8]);
        assert_eq!(
            &output[1..205],
            expected.map(i32::to_ne_bytes).as_flattened()
        );
    }

    #[test]
    fn reject_wrong_layout_without_touching_output() {
        let input = Inputs::default();
        let mut output = Plan::default();
        // SAFETY: Both objects are valid and all rejected requests must
        // return before dereferencing absent or incorrectly sized buffers.
        unsafe {
            for (a, b) in [(127, 204), (128, 205), (-1, 204), (128, 0)] {
                assert_eq!(feo_ryu_spv_modes(&input, a, &mut output, b), -1);
            }
            assert_eq!(
                feo_ryu_spv_modes(std::ptr::null(), 128, &mut output, 204),
                -1
            );
            assert_eq!(
                feo_ryu_spv_modes(&input, 128, std::ptr::null_mut(), 204),
                -1
            );
        }
        assert_eq!(output, Plan::default());
    }
}
