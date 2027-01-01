//! Generate the pinned Spv.Generator fixture corpus directly from Rust.
//! Keep the logical sections interleaved to exercise declaration sorting.
#[path = "../../translator/src/spirv.rs"]
mod spirv;

use std::{env, fs, path::PathBuf};

const NONE: u32 = u32::MAX;

fn string(s: &str) -> Vec<u32> {
    let mut bytes = s.as_bytes().to_vec();
    bytes.resize((bytes.len() + 4) & !3, 0);
    bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}

#[derive(Default)]
struct Section {
    words: Vec<u32>,
    size: usize,
}

impl Section {
    fn emit(&mut self, op: u32, ty: u32, id: u32, args: &[u32]) {
        self.words.extend([op, ty, id, args.len() as u32]);
        self.words.extend(args);
        self.size += 1 + usize::from(ty != NONE) + usize::from(id != NONE) + args.len();
    }
}

fn build(i: u32) -> Vec<u8> {
    let mut batch = vec![0x10300, 0, 0, 1, 0, 0, 0, 0];
    batch.push(1);
    if i & 1 != 0 {
        batch.push(10);
    }
    if i & 2 != 0 {
        batch.push(11);
    }
    batch[4] = batch.len() as u32;
    let mut size = 8 + (batch.len() - 8) * 2;
    if i & 4 != 0 {
        let words = string("SPV_KHR_storage_buffer_storage_class");
        size += 1 + words.len();
        batch.push(words.len() as u32);
        batch.extend(words);
    }
    batch[5] = batch.len() as u32;
    let mut module = Section::default();
    let mut f = Section::default();
    let mut bound = 1;
    let mut id = || {
        let n = bound;
        bound += 1;
        n
    };
    if i & 8 != 0 {
        module.emit(11, NONE, id(), &string("GLSL.std.450"));
    }
    let u = id();
    module.emit(21, NONE, u, &[32, 0]);
    let c = id();
    module.emit(43, u, c, &[i + 1]);
    let ptr = id();
    module.emit(32, NONE, ptr, &[6, u]);
    // The reference assigns a fresh ID when a variable moves to globals.
    id();
    let var = id();
    module.emit(59, ptr, var, &[6, c]);
    let mut name = vec![var];
    name.extend(string(&format!("value{}", "k".repeat((i % 13) as usize))));
    module.emit(5, NONE, NONE, &name);
    let array = id();
    module.emit(28, NONE, array, &[u, c]);
    module.emit(71, NONE, NONE, &[array, 6, 4]);
    for (flag, op, args, value) in [
        (1, 22, &[64][..], (f64::from(i) + 0.25).to_bits()),
        (
            2,
            21,
            &[64, 1][..],
            (-4294967297_i64 * (i64::from(i) + 1)) as u64,
        ),
    ] {
        if i & flag != 0 {
            let ty = id();
            module.emit(op, NONE, ty, args);
            module.emit(43, ty, id(), &[value as u32, (value >> 32) as u32]);
        }
    }
    if i & 16 != 0 {
        module.emit(30, NONE, id(), &vec![u; 6 + (i % 30) as usize]);
    }
    let void = id();
    module.emit(19, NONE, void, &[]);
    let signature = id();
    module.emit(33, NONE, signature, &[void]);
    let main = id();
    let mut entry = vec![5, main];
    entry.extend(string(&format!("main{i}")));
    module.emit(15, NONE, NONE, &entry);
    module.emit(16, NONE, NONE, &[main, 17, 1 + i % 32, 1 + i % 4, 1]);
    f.emit(54, void, main, &[0, signature]);
    f.emit(248, NONE, id(), &[]);
    let mut value = c;
    for j in 0..i + 1024 * u32::from(i.is_multiple_of(64)) {
        let rhs = if j == 0 {
            c
        } else {
            let rhs = id();
            module.emit(43, u, rhs, &[1 + (j ^ i)]);
            rhs
        };
        let result = id();
        f.emit(128, u, result, &[value, rhs]);
        value = result;
    }
    if i & 32 != 0 {
        let target = id();
        f.emit(249, NONE, NONE, &[target]);
        f.emit(248, NONE, target, &[]);
    }
    f.emit(62, NONE, NONE, &[var, value]);
    f.emit(253, NONE, NONE, &[]);
    f.emit(56, NONE, NONE, &[]);
    batch[1] = bound;
    batch.extend(module.words);
    batch[6] = batch.len() as u32;
    batch.extend(f.words);
    batch[7] = batch.len() as u32;
    let mut output = vec![0; size + module.size + f.size];
    // SAFETY: the vectors have independent, initialized storage. Each trial
    // contains at most 1,216 additions and fits comfortably in a u32.
    let status = unsafe {
        spirv::feo_spirv_generate(
            batch.as_ptr(),
            batch.len() as u32,
            output.as_mut_ptr(),
            output.len() as u32,
        )
    };
    assert_eq!(status, 0, "fixture {i}");
    output.into_iter().flat_map(u32::to_le_bytes).collect()
}

fn main() {
    let dest = PathBuf::from(env::args_os().nth(1).unwrap());
    for i in 0..256 {
        fs::write(dest.join(format!("{i}.spv")), build(i)).unwrap();
    }
}
