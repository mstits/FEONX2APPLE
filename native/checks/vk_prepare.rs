//! Synthetic Vulkan fallback inputs only. Structurally valid streams may
//! contain arbitrary operands, so only complete shaders reach SPIRV-Cross.
#[path = "../vk_msl.rs"]
mod vk_msl;
#[path = "../vk_prepare.rs"]
mod vk_prepare;

mod vk_result;
use std::{borrow::Cow, hint::black_box, time::Instant};
use vk_result::{KEY, bytes};

unsafe extern "C" {
    fn reference(raw: *const u32, n: usize, out: *mut u32, limit: usize, repeat: usize) -> isize;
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

fn shader(i: u32, multi: bool) -> Vec<u32> {
    let mut code = vec![0x0723_0203, 0x10000, 0, if multi { 7 } else { 5 }, 0];
    emit(&mut code, 17, &[1]); // Shader
    emit(&mut code, 14, &[0, 1]); // Logical GLSL450
    emit(&mut code, 15, &[5, 3, u32::from_le_bytes(*b"main"), 0]);
    if multi {
        emit(&mut code, 15, &[5, 5, u32::from_le_bytes(*b"next"), 0]);
    }
    emit(&mut code, 16, &[3, 17, 1 + i % 32, 1 + i / 32, 1]);
    if multi {
        emit(&mut code, 16, &[5, 17, 1, 1 + i % 8, 2]);
    }
    emit(&mut code, 5, &[3, u32::from_le_bytes(*b"min\0")]);
    emit(&mut code, 19, &[1]); // void
    emit(&mut code, 33, &[2, 1]); // function type
    for id in [3, 5].into_iter().take(1 + usize::from(multi)) {
        emit(&mut code, 54, &[1, id, 0, 2]);
        emit(&mut code, 248, &[id + 1]); // label
        emit(&mut code, 253, &[]);
        emit(&mut code, 56, &[]);
    }
    code
}

fn original(code: &[u32], out: &mut [u32], repeat: usize) -> usize {
    // SAFETY: reference receives aligned words and checks output capacity.
    let n = unsafe {
        reference(
            code.as_ptr(),
            code.len(),
            out.as_mut_ptr(),
            out.len(),
            repeat,
        )
    };
    usize::try_from(n).unwrap()
}

fn port(input: &[u8], out: &mut [u32], repeat: usize) -> usize {
    for _ in 1..repeat {
        black_box(vk_prepare::prepare(input).unwrap());
    }
    match vk_prepare::prepare(input) {
        Ok(words) => {
            out[..words.len()].copy_from_slice(&words);
            words.len()
        }
        Err(vk_prepare::Error::Malformed) => 0,
        Err(vk_prepare::Error::Allocation) => panic!("unexpected allocation failure"),
    }
}

fn with_offset<T>(code: &[u32], offset: usize, check: impl FnOnce(&[u8]) -> T) -> T {
    let mut storage = vec![0u32; code.len() + 1];
    // SAFETY: an extra word permits offsets 0..=3. All bit patterns are
    // valid u32 values, and the storage remains exclusively borrowed.
    let bytes_mut = unsafe {
        std::slice::from_raw_parts_mut(
            storage.as_mut_ptr().cast::<u8>(),
            size_of_val(storage.as_slice()),
        )
    };
    let input = &mut bytes_mut[offset..offset + size_of_val(code)];
    input.copy_from_slice(bytes(code));
    check(input)
}

fn compare(code: &[u32], valid: bool, offset: usize) {
    let mut a = vec![0; code.len() * 2];
    let mut b = a.clone();
    let n = original(code, &mut a, 1);
    assert_eq!(n != 0, valid);
    assert_eq!(with_offset(code, offset, |input| port(input, &mut b, 1)), n);
    assert_eq!(a[..n], b[..n]);
}

fn translation(code: &[u32], offset: usize) -> vk_result::Output {
    let expected = vk_result::pinned(code, Some(KEY));
    let actual = with_offset(code, offset, |input| vk_result::adapted(input, Some(KEY)));
    assert_eq!(expected, actual);
    actual
}

fn benchmark() {
    let mut times = [Vec::new(), Vec::new()];
    for trial in 0..200 {
        let code = synthetic(trial, 32 + trial % 32);
        let mut out = [vec![0; code.len() * 2], vec![0; code.len() * 2]];
        for i in [trial as usize % 2, 1 - trial as usize % 2] {
            let start = Instant::now();
            let n = if i == 0 {
                original(&code, &mut out[i], 16)
            } else {
                port(bytes(&code), &mut out[i], 16)
            };
            times[i].push(start.elapsed() / 16);
            assert!(n > 0);
            out[i].truncate(n);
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
    vk_result::check_null();
    for i in 0..256 {
        let mut code = synthetic(i, 1 + i % 11);
        let offset = i as usize % 4;
        compare(&code, true, 0);
        compare(&code, true, offset);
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
            assert_eq!(translation(&code, offset).status, 0);
            code.pop();
        }
        let module = shader(i, false);
        let compute = translation(&module, offset);
        assert_eq!(compute.entries.len(), 1);
        assert_eq!(compute.entries[0].stage, 2);
        assert_eq!(
            compute.entries[0].wg,
            [(1 + i % 32) as u16, (1 + i / 32) as u16, 1]
        );
        let multi = translation(&shader(i, true), offset);
        assert_eq!(multi.entries.len(), 2);
        assert!(multi.entries.iter().all(|e| e.stage == 2));
        assert_ne!(multi.entries[0].wg, multi.entries[1].wg);
        // The function name must be stripped, forcing output reservation.
        // Inject an impossible capacity to check the fallible Rust path.
        let failed =
            vk_prepare::prepare_with(bytes(&module), |vec, _| vec.try_reserve_exact(usize::MAX));
        assert!(matches!(failed, Err(vk_prepare::Error::Allocation)));
        let buffers = 1 + i % 42;
        let frag = fragment(i, buffers);
        let fragment = translation(&frag, offset);
        assert_eq!(fragment.entries.len(), 1);
        let e = &fragment.entries[0];
        assert_eq!(e.stage, 1);
        assert!(e.resources.len() >= buffers as usize);
        assert!(e.dual.is_some());
        // No edits for this shader. Borrow the aligned module verbatim
        // and guarantee an aligned owned copy at all other offsets.
        let words = vk_prepare::prepare(bytes(&frag)).unwrap();
        assert!(matches!(words, Cow::Borrowed(w) if w.as_ptr() == frag.as_ptr()));
        with_offset(&frag, 1 + i as usize % 3, |input| {
            let copy = vk_prepare::prepare(input).unwrap();
            assert!(matches!(copy, Cow::Owned(_)));
            assert_eq!(&*copy, frag);
        });
    }
    let mut longest = vec![0x0723_0203, 0x10000, 0, 0, 0];
    emit(&mut longest, 30, &vec![u32::MAX; 65534]);
    compare(&longest, true, 1);
    longest.pop();
    compare(&longest, false, 3);
    println!(
        "Vulkan fallback matched 256 word streams, 2,560 malformed cases, length boundaries and 256 each of compute, multi-entry and dual-source fragment translations"
    );
    benchmark();
}
