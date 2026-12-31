//! Synthetic Vulkan fallback inputs only. Structurally valid streams may
//! contain arbitrary operands, so only complete shaders reach SPIRV-Cross.
#[path = "../vk_msl.rs"]
mod vk_msl;
#[path = "../vk_prepare.rs"]
mod vk_prepare;

use std::{ptr, time::Instant};

type Pass = unsafe extern "C" fn(*const u32, usize, *mut u32, usize, usize) -> isize;
unsafe extern "C" {
    fn reference(raw: *const u32, n: usize, out: *mut u32, limit: usize, repeat: usize) -> isize;
    fn adapted(raw: *const u32, n: usize, out: *mut u32, limit: usize, repeat: usize) -> isize;
    fn check_shader(raw: *const u32, n: usize, expected: i32) -> bool;
    fn check_fragment(raw: *const u32, n: usize, buffers: u32) -> bool;
    fn reject_resize(raw: *const u32, n: usize) -> i32;
}

// Two fragment outputs of identical type and a sum of active uniform
// buffers. Above 31 buffers this exercises real argument-buffer lowering.
fn fragment(i: u32, buffers: u32) -> Vec<u32> {
    let mut code = vec![0x0723_0203, 0x10000, 0, 20 + buffers * 4, 0];
    emit(&mut code, 17, &[1]);
    emit(&mut code, 14, &[0, 1]);
    emit(
        &mut code,
        15,
        &[4, 3, u32::from_le_bytes(*b"main"), 0, 8, 9],
    );
    emit(&mut code, 16, &[3, 7]); // OriginUpperLeft
    emit(&mut code, 71, &[8, 30, 0]); // Location
    emit(&mut code, 71, &[9, 30, 1]);
    emit(&mut code, 71, &[10, 2]); // Block
    emit(&mut code, 72, &[10, 0, 35, 0]); // Offset
    for j in 0..buffers {
        emit(&mut code, 71, &[20 + 4 * j, 34, (i + j) % 8]); // DescriptorSet
        emit(&mut code, 71, &[20 + 4 * j, 33, (j + i) % 128]); // Binding
    }
    emit(&mut code, 19, &[1]);
    emit(&mut code, 33, &[2, 1]);
    emit(&mut code, 22, &[5, 32]); // float
    emit(&mut code, 23, &[6, 5, 4]); // float4
    emit(&mut code, 32, &[7, 3, 6]);
    emit(&mut code, 59, &[7, 8, 3]);
    emit(&mut code, 59, &[7, 9, 3]);
    emit(&mut code, 30, &[10, 6]);
    emit(&mut code, 32, &[11, 2, 10]);
    emit(&mut code, 21, &[13, 32, 0]);
    emit(&mut code, 43, &[13, 14, 0]);
    emit(&mut code, 32, &[15, 2, 6]);
    for j in 0..buffers {
        emit(&mut code, 59, &[11, 20 + 4 * j, 2]); // Uniform
    }
    emit(&mut code, 54, &[1, 3, 0, 2]);
    emit(&mut code, 248, &[4]);
    let mut sum = 22;
    for j in 0..buffers {
        let v = 20 + 4 * j;
        emit(&mut code, 65, &[15, v + 1, v, 14]); // AccessChain
        emit(&mut code, 61, &[6, v + 2, v + 1]); // Load
        if j != 0 {
            emit(&mut code, 129, &[6, v + 3, sum, v + 2]); // FAdd
            sum = v + 3;
        }
    }
    emit(&mut code, 62, &[8, sum]);
    emit(&mut code, 62, &[9, 22]);
    emit(&mut code, 253, &[]);
    emit(&mut code, 56, &[]);
    code
}

fn emit(code: &mut Vec<u32>, opcode: u32, operands: &[u32]) {
    code.push(((operands.len() as u32 + 1) << 16) | opcode);
    code.extend_from_slice(operands);
}

fn synthetic(seed: u32, groups: u32) -> Vec<u32> {
    let mut code = vec![0x0723_0203, 0x10000, seed, u32::MAX, 0];
    for i in 0..groups {
        let k = i + seed;
        let [a, b, s, f] = [1, 2, 3, 4].map(|id| id + i * 8);
        let stride = 4 * (k + 1);
        if k & 1 != 0 {
            emit(&mut code, 5, &[f, k, 0]);
        }
        emit(&mut code, 5, &[s, k, 0]);
        emit(&mut code, 72, &[s, 0, 6, stride]);
        emit(&mut code, 72, &[s, 1, 6, stride + 4]);
        emit(&mut code, 72, &[s, 0, 6, stride + 8]);
        emit(&mut code, 72, &[s, u32::MAX, 6, k]);
        if k & 2 != 0 {
            emit(&mut code, 71, &[b, 6, 64]);
        }
        emit(&mut code, 28, &[a, 0, 1]);
        emit(&mut code, 29, &[b, 2]);
        emit(&mut code, 30, &[s, a, b]);
        if k & 4 != 0 {
            emit(&mut code, 30, &[s, b, b]);
        }
        if k & 8 != 0 {
            emit(&mut code, 71, &[a, 6, 128]);
        }
        if k & 16 != 0 {
            emit(&mut code, 54, &[1, f, 0, 2]);
        }
        if k & 32 != 0 {
            emit(&mut code, 72, &[u32::MAX, 0, 6, k]);
        }
        if k & 64 != 0 {
            emit(&mut code, 5, &[f]);
        }
        if k & 128 != 0 {
            for op in [5, 28, 29, 30, 54, 71, 72, 65535] {
                emit(&mut code, op, &[]);
            }
        }
    }
    code
}

fn shader(i: u32) -> Vec<u32> {
    let mut code = vec![0x0723_0203, 0x10000, 0, 5, 0];
    emit(&mut code, 17, &[1]); // Shader
    emit(&mut code, 14, &[0, 1]); // Logical GLSL450
    emit(&mut code, 15, &[5, 3, u32::from_le_bytes(*b"main"), 0]);
    emit(&mut code, 16, &[3, 17, 1 + i % 32, 1 + i / 32, 1]);
    emit(&mut code, 5, &[3, u32::from_le_bytes(*b"min\0")]);
    emit(&mut code, 19, &[1]); // void
    emit(&mut code, 33, &[2, 1]); // function type
    emit(&mut code, 54, &[1, 3, 0, 2]);
    emit(&mut code, 248, &[4]); // label
    emit(&mut code, 253, &[]);
    emit(&mut code, 56, &[]);
    code
}

fn output(pass: Pass, code: &[u32], offset: usize) -> Vec<u32> {
    let mut out = vec![0; code.len() * 2];
    let mut input = vec![0u32; code.len() + 1];
    // SAFETY: an extra word allows every byte offset 0..=3. The reference
    // gets aligned input only. Both shims check output capacity.
    let n = unsafe {
        let p = input.as_mut_ptr().byte_add(offset);
        ptr::copy_nonoverlapping(code.as_ptr().cast::<u8>(), p.cast(), size_of_val(code));
        pass(p, code.len(), out.as_mut_ptr(), out.len(), 1)
    };
    assert!((0..=out.len() as isize).contains(&n));
    out.truncate(n as usize);
    out
}

fn compare(code: &[u32], valid: bool, offset: usize) {
    let expected = output(reference, code, 0);
    assert_eq!(!expected.is_empty(), valid);
    assert_eq!(output(adapted, code, offset), expected);
}

fn benchmark() {
    let mut times = [Vec::new(), Vec::new()];
    for trial in 0..200 {
        let code = synthetic(trial, 32 + trial % 32);
        let mut out = [vec![0; code.len() * 2], vec![0; code.len() * 2]];
        for i in [trial as usize % 2, 1 - trial as usize % 2] {
            let pass = [reference as Pass, adapted][i];
            let start = Instant::now();
            let n = unsafe {
                pass(
                    code.as_ptr(),
                    code.len(),
                    out[i].as_mut_ptr(),
                    out[i].len(),
                    16,
                )
            };
            times[i].push(start.elapsed() / 16);
            assert!(n > 0);
            out[i].truncate(n as usize);
        }
        assert_eq!(out[0], out[1]);
    }
    let [original, rust] = times.map(|mut t| {
        t.sort_unstable();
        t[100]
    });
    println!("Vulkan fallback preparation, 200 paired medians, C++ {original:?}, Rust {rust:?}");
}

fn main() {
    for i in 0..256 {
        let mut code = synthetic(i, 1 + i % 11);
        let offset = i as usize % 4;
        compare(&code, true, 0);
        compare(&code, true, offset);
        assert_eq!(unsafe { reject_resize(code.as_ptr(), code.len()) }, -1);
        for len in 0..=5 {
            compare(&code[..len], false, offset);
        }
        for field in [0, 4] {
            code[field] ^= i + 1;
            compare(&code, false, offset);
            code[field] ^= i + 1;
        }
        for word in [i, (65535 << 16) | i] {
            code.push(word);
            compare(&code, false, offset);
            assert!(unsafe { check_shader(code.as_ptr(), code.len(), 0) });
            code.pop();
        }
        let module = shader(i);
        assert!(unsafe { check_shader(module.as_ptr(), module.len(), 1) });
        let buffers = 1 + i % 42;
        let frag = fragment(i, buffers);
        assert!(unsafe { check_fragment(frag.as_ptr(), frag.len(), buffers) });
    }
    let mut longest = vec![0x0723_0203, 0x10000, 0, 0, 0];
    emit(&mut longest, 30, &vec![u32::MAX; 65534]);
    compare(&longest, true, 1);
    longest.pop();
    compare(&longest, false, 3);
    println!(
        "Vulkan fallback matched 256 word streams, 2,560 malformed cases, length boundaries and 256 compute and 256 dual-source fragment translations"
    );
    benchmark();
}
